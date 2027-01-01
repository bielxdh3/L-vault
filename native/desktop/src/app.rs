use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use eframe::egui::{self, WidgetInfo, accesskit::Role};

use crate::dashboard::{DashboardData, DashboardError, read_dashboard};
use crate::gmail::{self, GmailData, GmailMessage, GmailQuery, read_gmail, read_gmail_message};
use crate::health::{HealthData, read_health_with};
use crate::history::{HistoryData, HistoryRun, RECENT_RUN_LIMIT, read_history};
use crate::protection::{Replica, windows_tasks};
use crate::runner::{BackupChoice, backup_running, find_program, launch};
use crate::settings::{ConfigData, Folder, FolderState, SettingsData, TEXT_LIMIT, read_settings};
use crate::timeline::{
    Confidence, PAGE_SIZE, TimelineData, TimelineDetail, TimelineItem, TimelineQuery, read_timeline,
};
use crate::transfer::Kind;
use crate::watch::{Stamp, Version, Watch};

mod clone_view;
mod create_view;
mod item_view;
mod maintenance_view;
mod photos_view;
mod resilience_view;
mod search_view;
mod settings_view;
mod transfer_view;

use clone_view::DataCloneView;
use create_view::CreateVault;
use item_view::{ItemActions, TemporaryCopies};
use maintenance_view::Upkeep;
use photos_view::Photos;
use resilience_view::ResilienceView;
use search_view::SearchView;
use settings_view::SettingsView;
use transfer_view::Transfers;

const NAVIGATION_WIDTH: f32 = 224.0;
// Twelve of these fit the smallest window.
const NAVIGATION_BUTTON: f32 = 36.0;
// How much of the recorded diagnostics a report row shows before its details are opened.
const WARNING_LIMIT: usize = 20;
const EXCERPT_LIMIT: usize = 500;
// A record that stays unreadable must not keep the whole vault being read.
const PARTIAL_RETRIES: u8 = 3;
const CUT_TEXT: &str =
    " Valor cortado por ser longo demais; o completo está em config/config.yaml.";
// How often the screens that show runs look for changes, whoever started them.
const FOLLOW_INTERVAL: Duration = Duration::from_secs(2);

const BUSY: &str = "Há um backup em andamento neste cofre. Aguarde para iniciar outro.";
const ACTIONS_LOADING: &str = "As ações aparecem quando a leitura do cofre terminar.";
const ACTIONS_UNAVAILABLE: &str = "Ações indisponíveis: não foi possível ler o índice do cofre. Use Atualizar para tentar de novo.";
const NOT_UPDATED: &str = "Não foi possível atualizar. Exibindo a última leitura.";

const NO_PROGRAM: &str = "Não encontrei a linha de comando do L-Vault. Defina LOCALVAULT_CLI com \
                          o caminho completo ou coloque localvault no PATH.";

fn installed_program() -> Option<PathBuf> {
    find_program(
        std::env::var_os("LOCALVAULT_CLI"),
        std::env::var_os("PATH"),
        std::env::current_exe().ok().as_deref(),
    )
}

// Program, vault and routine; the result arrives with the exit code. The tests replace it.
type Launcher =
    Arc<dyn Fn(&Path, &Path, BackupChoice) -> std::io::Result<Receiver<Option<i32>>> + Send + Sync>;

// What came of asking to start a routine.
enum Started {
    Running(Receiver<Option<i32>>),
    Busy,
    Failed(String),
}

// A routine waiting for the user's confirmation.
struct Request {
    choice: BackupChoice,
    root: PathBuf,
    program: PathBuf,
    focus: bool,
}

// A routine this window started.
struct Running {
    choice: BackupChoice,
    root: PathBuf,
    done: Receiver<Option<i32>>,
}

type Read<T> = Receiver<Result<T, DashboardError>>;
type Job<T> = Box<dyn FnOnce() -> Result<T, DashboardError> + Send>;

// At most one read of a kind runs at a time, so refreshing never piles up threads. A request made
// meanwhile waits for it, replacing any older request, and the superseded result is dropped.
struct Reader<T> {
    name: &'static str,
    receiver: Option<Read<T>>,
    queued: Option<Job<T>>,
}

impl<T: Send + 'static> Reader<T> {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            receiver: None,
            queued: None,
        }
    }

    fn pending(&self) -> bool {
        self.receiver.is_some()
    }

    fn start(&mut self, job: impl FnOnce() -> Result<T, DashboardError> + Send + 'static) {
        if self.pending() {
            self.queued = Some(Box::new(job));
        } else {
            self.receiver = spawn_read(self.name, job);
        }
    }

    // The result of the latest request, once it has finished.
    fn poll(&mut self, context: &egui::Context) -> Option<Result<T, DashboardError>> {
        let result = poll_read(&mut self.receiver, context)?;
        let Some(job) = self.queued.take() else {
            return Some(result);
        };
        self.start(job);
        if self.pending() {
            context.request_repaint();
            None
        } else {
            Some(Err(DashboardError::IndexUnreadable))
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Screen {
    Dashboard,
    Health,
    Backups,
    Gmail,
    Timeline,
    Photos,
    Reports,
    Restore,
    Replica,
    DataClone,
    Maintenance,
    Settings,
}

pub struct DesktopApp {
    screen: Screen,
    dashboard_root: Option<PathBuf>,
    dashboard: DashboardState,
    resilience: ResilienceView,
    // `None` with no health read pending means the health data could not be read.
    health: Option<HealthData>,
    // Each read publishes on its own, so a slow one does not hold the other screen back.
    dashboard_read: Reader<DashboardData>,
    health_read: Reader<HealthData>,
    health_retries: u8,
    // The Windows task list, kept once answered until Saúde is opened or refreshed; a failed
    // question is asked again. The tests replace the question.
    tasks: Arc<OnceLock<String>>,
    query_tasks: fn() -> Option<String>,
    // As `history_failed`, for the settings screen.
    settings_failed: bool,
    // What is on screen includes something the latest read could not bring.
    settings_old: bool,
    // Shared by backups and reports. `None` with no read pending means it could not be read.
    history: Option<HistoryData>,
    history_read: Reader<HistoryData>,
    // `None` with no read pending means the vault folder could not be read.
    settings: Option<SettingsData>,
    settings_read: Reader<SettingsData>,
    settings_editor: SettingsView,
    // The last read failed, so reading again must not bring the loading card back.
    history_failed: bool,
    health_failed: bool,
    // As `history_failed`, for data that stays on screen after a failed refresh.
    dashboard_failed: bool,
    timeline_failed: bool,
    // The vault's version each screen was read at. One behind is read again, behind what is on
    // screen, whatever changed the vault and whenever it did.
    watch: Watch,
    dashboard_stamp: Stamp,
    health_stamp: Stamp,
    settings_stamp: Stamp,
    history_stamp: Stamp,
    timeline_stamp: Stamp,
    // The timeline read under way keeps the list shown and its scroll position.
    timeline_refreshing: bool,
    // `None` with no timeline read pending means the catalog could not be read.
    timeline: Option<TimelineData>,
    timeline_read: Reader<TimelineData>,
    timeline_invalidated: bool,
    timeline_reset_scroll: bool,
    // The filters in the form, and the ones last applied to the list.
    timeline_draft: TimelineQuery,
    timeline_query: TimelineQuery,
    // The timeline button to focus when the screen is shown again after a detail.
    timeline_focus: Option<TimelineDetail>,
    // `None` with no Gmail read pending means the messages could not be read.
    gmail: Option<GmailData>,
    gmail_read: Reader<GmailData>,
    gmail_stamp: Stamp,
    gmail_failed: bool,
    // The user asked for another list; the old one only keeps the pager in place meanwhile.
    gmail_requested: bool,
    // The filters in the form, and the ones last applied to the list.
    gmail_draft: GmailQuery,
    gmail_query: GmailQuery,
    // The message asked for; the list is shown while there is none.
    opened: Option<i64>,
    message: Option<GmailMessage>,
    message_read: Reader<GmailMessage>,
    // Where "back" returns when the message was opened from the timeline.
    message_origin: Option<TimelineDetail>,
    focus_back: bool,
    photos: Photos,
    search: SearchView,
    creation: CreateVault,
    transfers: Transfers,
    data_clone: DataCloneView,
    upkeep: Upkeep,
    actions: ItemActions,
    temporary_copies: TemporaryCopies,
    // The row to focus when the list is shown again after a message.
    return_focus: Option<i64>,
    // Shows a photo or video in the file manager.
    reveal: fn(&Path) -> std::io::Result<()>,
    launcher: Launcher,
    // Where the command line is. The tests replace it.
    program: fn() -> Option<PathBuf>,
    request: Option<Request>,
    // Looking for the command line, then starting it: both touch the disk, away from the screen.
    preparing: Option<(BackupChoice, PathBuf)>,
    program_read: Reader<Option<PathBuf>>,
    starting: Option<(BackupChoice, PathBuf)>,
    launch_read: Reader<Started>,
    running: Option<Running>,
    // How the last routine started here ended, and in which vault.
    notice: Option<(PathBuf, String)>,
    // A backup is running on the open vault, whoever started it.
    busy: bool,
    // Whether a backup runs, and the vault's version.
    probe: Reader<(bool, Option<Version>)>,
    followed_at: Instant,
    // Set by the open button; the window shell shows the dialog, as only it has the parent handle.
    open_requested: bool,
    // Set by the create button; the window shell shows the folder picker.
    create_requested: bool,
}

enum DashboardState {
    NotLoaded,
    Loading,
    Loaded(DashboardData),
    Unavailable,
}

enum DashboardAction {
    OpenMedia(PathBuf),
    OpenGeneric(PathBuf),
    SaveCopy(PathBuf),
    Delete(String),
}

impl Default for DesktopApp {
    fn default() -> Self {
        Self {
            screen: Screen::Dashboard,
            dashboard_root: None,
            dashboard: DashboardState::NotLoaded,
            resilience: ResilienceView::default(),
            health: None,
            dashboard_read: Reader::new("lvault-dashboard-read"),
            health_read: Reader::new("lvault-health-read"),
            health_retries: 0,
            tasks: Arc::default(),
            query_tasks: windows_tasks,
            settings_failed: false,
            settings_old: false,
            history: None,
            history_read: Reader::new("lvault-history-read"),
            settings: None,
            settings_read: Reader::new("lvault-settings-read"),
            settings_editor: SettingsView::default(),
            history_failed: false,
            health_failed: false,
            dashboard_failed: false,
            timeline_failed: false,
            watch: Watch::default(),
            dashboard_stamp: Stamp::default(),
            health_stamp: Stamp::default(),
            settings_stamp: Stamp::default(),
            history_stamp: Stamp::default(),
            timeline_stamp: Stamp::default(),
            timeline_refreshing: false,
            timeline: None,
            timeline_read: Reader::new("lvault-timeline-read"),
            timeline_invalidated: false,
            timeline_reset_scroll: false,
            timeline_draft: TimelineQuery::default(),
            timeline_query: TimelineQuery::default(),
            timeline_focus: None,
            gmail: None,
            gmail_read: Reader::new("lvault-gmail-read"),
            gmail_stamp: Stamp::default(),
            gmail_failed: false,
            gmail_requested: false,
            gmail_draft: GmailQuery::default(),
            gmail_query: GmailQuery::default(),
            opened: None,
            message: None,
            message_read: Reader::new("lvault-gmail-message"),
            message_origin: None,
            focus_back: false,
            photos: Photos::default(),
            search: SearchView::default(),
            creation: CreateVault::default(),
            transfers: Transfers::default(),
            data_clone: DataCloneView::default(),
            upkeep: Upkeep::default(),
            actions: ItemActions::default(),
            temporary_copies: TemporaryCopies::default(),
            return_focus: None,
            reveal: show_in_folder,
            launcher: Arc::new(launch),
            program: installed_program,
            request: None,
            preparing: None,
            program_read: Reader::new("lvault-program-search"),
            starting: None,
            launch_read: Reader::new("lvault-backup-start"),
            running: None,
            notice: None,
            busy: false,
            probe: Reader::new("lvault-probe"),
            followed_at: Instant::now(),
            open_requested: false,
            create_requested: false,
        }
    }
}

impl DesktopApp {
    pub fn from_environment() -> Self {
        let mut app = Self::default();
        app.temporary_copies.initialize_default();
        if let Some(root) = std::env::var_os("LOCALVAULT_ROOT").filter(|root| !root.is_empty()) {
            app.load_root(PathBuf::from(root));
        }
        app
    }

    pub fn screen(&self) -> Screen {
        self.screen
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let available = ui.available_size();

        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(NAVIGATION_WIDTH, available.y),
                egui::Layout::top_down(egui::Align::Min),
                |ui| self.navigation(ui, available.y),
            );

            ui.separator();

            let content_width = ui.available_width();
            ui.allocate_ui_with_layout(
                egui::vec2(content_width, available.y),
                egui::Layout::top_down(egui::Align::Min),
                |ui| self.content(ui),
            );
        });
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        ui.add_space(28.0);
        match self.screen {
            Screen::Dashboard => self.dashboard_content(ui),
            Screen::Health => self.health_content(ui),
            Screen::Backups => self.backups_content(ui),
            Screen::Gmail => self.gmail_content(ui),
            Screen::Timeline => self.timeline_content(ui),
            Screen::Photos => self.photos_content(ui),
            Screen::Reports => self.reports_content(ui),
            Screen::Restore => self.transfer_content(ui, Kind::Restore),
            Screen::Replica => self.transfer_content(ui, Kind::Replica),
            Screen::DataClone => self.data_clone_content(ui),
            Screen::Maintenance => self.maintenance_content(ui),
            Screen::Settings => self.settings_content(ui),
        }
    }

    // Title and vault actions shared by all screens.
    fn header(&mut self, ui: &mut egui::Ui, title: &'static str) {
        self.poll_reads(ui.ctx());
        // Each screen waits only for the read it shows.
        let loading = match self.screen {
            Screen::Dashboard => matches!(self.dashboard, DashboardState::Loading),
            Screen::Health => self.health_loading(),
            Screen::Timeline => self.timeline_loading(),
            Screen::Gmail => self.gmail_loading(),
            Screen::Photos => self.photos_loading(),
            Screen::Settings => self.settings_loading(),
            Screen::DataClone => self.data_clone.busy(),
            // These screens show nothing read in the background from the vault.
            Screen::Restore | Screen::Replica | Screen::Maintenance => false,
            // Following a run reads again behind the list, which stays on screen.
            Screen::Backups | Screen::Reports => self.history_loading(),
        };

        ui.horizontal_top(|ui| {
            heading(ui, title);

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if self.dashboard_root.is_some()
                    && ui
                        .add_enabled(!loading, egui::Button::new("Atualizar"))
                        .clicked()
                {
                    self.reload_dashboard();
                }
                let label = if self.dashboard_root.is_some() {
                    "Abrir outro cofre"
                } else {
                    "Abrir cofre"
                };
                if ui.add_enabled(!loading, egui::Button::new(label)).clicked() {
                    self.open_requested = true;
                }
                let create =
                    ui.add_enabled(!self.creation.busy(), egui::Button::new("Criar cofre"));
                if self.creation.take_focus_return() {
                    create.request_focus();
                }
                if create.clicked() {
                    self.create_requested = true;
                }
            });
        });
        let program = self.program;
        self.creation.show(ui, program);
        if self.shows_an_old_read() {
            announced(ui, NOT_UPDATED);
        }
        self.actions.show_save_status(ui);
        if let Some(request) = self.actions.show_open_copy_warning(ui) {
            self.actions
                .start_open_copy(request, &mut self.temporary_copies);
            ui.ctx().request_repaint();
        }
        ui.add_space(28.0);
    }

    // Whether the screen still shows what was read before a refresh that failed.
    fn shows_an_old_read(&self) -> bool {
        match self.screen {
            Screen::Dashboard => {
                (self.dashboard_failed && matches!(self.dashboard, DashboardState::Loaded(_)))
                    || (self.resilience.failed && self.resilience.data.is_some())
            }
            Screen::Health => self.health_failed && self.health.is_some(),
            Screen::Backups | Screen::Reports => self.history_failed && self.history.is_some(),
            Screen::Timeline => self.timeline_failed && self.timeline.is_some(),
            Screen::Gmail => self.gmail_failed && self.gmail.is_some(),
            Screen::Photos => self.photos.failed && self.photos.data.is_some(),
            Screen::Settings => self.settings_old && self.settings.is_some(),
            Screen::Restore | Screen::Replica | Screen::DataClone | Screen::Maintenance => false,
        }
    }

    fn health_content(&mut self, ui: &mut egui::Ui) {
        self.header(ui, "Saúde local");
        if self.health_loading() {
            loading_card(ui);
            return;
        }
        match (&self.dashboard, &self.health) {
            (_, Some(health)) => render_health(ui, health),
            (DashboardState::NotLoaded, None) => message_card(
                ui,
                "Nenhum cofre aberto",
                "Abra um cofre para ver os indicadores de saúde.",
            ),
            (_, None) => message_card(
                ui,
                "Saúde do cofre indisponível",
                "Não foi possível ler os registros de saúde do índice local.",
            ),
        }
    }

    fn backups_content(&mut self, ui: &mut egui::Ui) {
        self.header(ui, "Backups");
        self.backup_actions(ui, &BackupChoice::ALL);
        self.manifest_check(ui);
        if let Some(history) = self.history_or_card(ui) {
            render_backups(ui, history);
        }
    }

    fn reports_content(&mut self, ui: &mut egui::Ui) {
        self.header(ui, "Relatórios");
        if let Some(history) = self.history_or_card(ui) {
            render_reports(ui, history);
        }
    }

    fn settings_content(&mut self, ui: &mut egui::Ui) {
        self.header(ui, "Configuração");
        if self.settings_loading() {
            loading_card(ui);
            return;
        }
        self.settings_editor.show(
            ui,
            self.dashboard_root.as_deref(),
            self.settings.as_ref(),
            self.program,
        );
    }

    fn settings_loading(&self) -> bool {
        self.settings.is_none() && !self.settings_failed && self.settings_read.pending()
    }

    // Only the first read of a vault is waited for on screen.
    fn history_loading(&self) -> bool {
        self.history.is_none() && !self.history_failed && self.history_read.pending()
    }

    // The history, or a card saying why there is none to show.
    fn history_or_card(&self, ui: &mut egui::Ui) -> Option<&HistoryData> {
        if self.history_loading() {
            loading_card(ui);
            return None;
        }
        if self.history.is_none() {
            if self.dashboard_root.is_none() {
                message_card(
                    ui,
                    "Nenhum cofre aberto",
                    "Abra um cofre para ver o histórico.",
                );
            } else {
                message_card(
                    ui,
                    "Histórico indisponível",
                    "Não foi possível ler as execuções do índice local.",
                );
            }
        }
        self.history.as_ref()
    }

    fn timeline_content(&mut self, ui: &mut egui::Ui) {
        self.header(ui, "Linha do tempo");
        let loading = self.timeline_loading();
        let Some(data) = &self.timeline else {
            if loading {
                loading_card(ui);
            } else if self.dashboard_root.is_none() {
                message_card(
                    ui,
                    "Nenhum cofre aberto",
                    "Abra um cofre para ver a linha do tempo.",
                );
            } else {
                message_card(
                    ui,
                    "Linha do tempo indisponível",
                    "Não foi possível ler o catálogo do índice local.",
                );
            }
            return;
        };

        let mut focus = self.timeline_focus;
        let gone = !loading && focus.is_some_and(|target| !timeline_has_target(data, target));
        if gone {
            focus = None;
        }
        let mut request = timeline_filters(ui, &mut self.timeline_draft, data, gone);
        ui.add_space(12.0);
        // Keep the same pager widgets during a read so disabling them preserves their identity.
        if let Some(page) = page_bar(
            ui,
            (data.total, data.page, data.items.len(), PAGE_SIZE),
            !loading,
        ) {
            request = Some(TimelineQuery {
                page,
                ..self.timeline_query.clone()
            });
        }
        ui.add_space(12.0);
        let mut open = None;
        if loading {
            loading_card(ui);
        } else {
            open = timeline_list(
                ui,
                data,
                std::mem::take(&mut self.timeline_reset_scroll),
                &mut focus,
            );
        }
        self.timeline_focus = focus;

        if let Some(query) = request {
            self.timeline_query = query;
            self.load_timeline();
            ui.ctx().request_repaint();
        }
        if let Some(detail) = open {
            self.open_timeline_detail(detail);
            ui.ctx().request_repaint();
        }
    }

    fn gmail_content(&mut self, ui: &mut egui::Ui) {
        self.header(ui, "Gmail");
        if self.opened.is_none() {
            self.dashboard_removal_card(ui);
        }
        if self.opened.is_some() {
            self.message_content(ui);
            return;
        }
        let loading = self.gmail_loading();
        if self.gmail.is_none() && self.dashboard_root.is_none() {
            message_card(
                ui,
                "Nenhum cofre aberto",
                "Abra um cofre para ver os e-mails.",
            );
            return;
        }
        // A message no longer listed hands the focus to the filter button.
        let gone = !loading
            && self.return_focus.is_some_and(|id| {
                let listed = |data: &GmailData| data.items.iter().any(|item| item.id == id);
                !self.gmail.as_ref().is_some_and(listed)
            });
        if gone {
            self.return_focus = None;
        }
        let mut request = gmail_filters(ui, &mut self.gmail_draft, gone);
        ui.add_space(12.0);
        let mut open = None;
        let mut remove = None;
        let removable = self.actions.removal.idle() && !self.busy;
        match &self.gmail {
            Some(data) => {
                // Keep the same pager widgets during a read so disabling them preserves their identity.
                let pages = (data.total, data.page, data.items.len(), gmail::PAGE_SIZE);
                if let Some(page) = page_bar(ui, pages, !loading) {
                    request = Some(GmailQuery {
                        page,
                        ..self.gmail_query.clone()
                    });
                }
                ui.add_space(12.0);
                if loading {
                    loading_card(ui);
                } else {
                    (open, remove) = gmail_list(ui, data, &mut self.return_focus, removable);
                }
            }
            None if loading => loading_card(ui),
            None => message_card(
                ui,
                "Gmail indisponível",
                "Não foi possível ler os e-mails do índice local.",
            ),
        }

        if let Some(query) = request {
            self.gmail_query = query;
            self.gmail_failed = false;
            self.load_gmail();
            self.gmail_requested = self.gmail_read.pending();
            if !self.gmail_requested {
                self.gmail = None;
            }
            ui.ctx().request_repaint();
        }
        if let Some(id) = open {
            self.open_message(id);
            ui.ctx().request_repaint();
        }
        if let Some((stored, target)) = remove {
            self.ask_email_removal(ui.ctx(), stored, target);
            ui.ctx().request_repaint();
        }
    }

    fn message_content(&mut self, ui: &mut egui::Ui) {
        let label = if self.message_origin.is_some() {
            "Voltar para a linha do tempo"
        } else {
            "Voltar para a lista"
        };
        let back = ui.button(label);
        if std::mem::take(&mut self.focus_back) {
            back.request_focus();
        }
        ui.add_space(8.0);
        let stored = self
            .message
            .as_ref()
            .and_then(|message| message.path.clone());
        self.removal_card(ui, stored.as_deref());
        let mut open = None;
        let mut save = None;
        let mut remove = None;
        let removable = self.actions.removal.idle() && !self.busy;
        let save_enabled = self.actions.save_copy_enabled() && !self.busy;
        match &self.message {
            // A fixed id: the failure message above must not rename the buttons below it.
            Some(message) => {
                let fixed = egui::UiBuilder::new().scope_id(egui::Id::unique("gmail-message"));
                (open, save, remove) = ui
                    .scope_builder(fixed, |ui| {
                        render_message(ui, message, removable, save_enabled)
                    })
                    .inner;
            }
            None if self.message_read.pending() => loading_card(ui),
            None => message_card(
                ui,
                "Mensagem indisponível",
                "Não foi possível ler esta mensagem no índice local.",
            ),
        }
        if let Some(source) = open
            && let Some(root) = self.dashboard_root.clone()
        {
            self.actions.request_open_copy(root, source);
            ui.ctx().request_repaint();
        }
        if let Some(source) = save
            && let Some(root) = self.dashboard_root.clone()
        {
            self.actions.request_save_copy(root, source);
            ui.ctx().request_repaint();
        }
        if let Some((stored, target)) = remove {
            self.ask_email_removal(ui.ctx(), stored, target);
        }
        if back.clicked() {
            self.actions.removal.dismiss();
            if let Some(detail) = self.message_origin {
                self.close_message();
                self.return_to_timeline(detail);
            } else {
                let from = self.opened;
                self.close_message();
                self.return_focus = from;
            }
            ui.ctx().request_repaint();
        }
    }

    fn open_message(&mut self, id: i64) {
        if let Some(root) = self.dashboard_root.clone() {
            self.close_message();
            self.actions.removal.dismiss();
            self.opened = Some(id);
            self.focus_back = true;
            self.message_read
                .start(move || read_gmail_message(&root, id));
        }
    }

    fn open_message_from_timeline(&mut self, id: i64, detail: TimelineDetail) {
        if self.dashboard_root.is_none() {
            return;
        }
        self.navigate_to(Screen::Gmail);
        self.open_message(id);
        self.message_origin = Some(detail);
    }

    fn close_message(&mut self) {
        self.opened = None;
        self.return_focus = None;
        self.message = None;
        self.message_origin = None;
        // The read under way keeps its place, so the next one waits; its result is dropped.
        self.message_read.queued = None;
    }

    fn gmail_loading(&self) -> bool {
        (self.gmail_requested || self.gmail.is_none() && !self.gmail_failed)
            && self.gmail_read.pending()
    }

    fn load_gmail(&mut self) {
        if let Some(root) = self.dashboard_root.clone() {
            let query = self.gmail_query.clone();
            let read = self
                .gmail_stamp
                .before(&self.watch, &root, move |root| read_gmail(root, &query));
            self.gmail_read.start(read);
        }
    }

    fn health_loading(&self) -> bool {
        self.health.is_none() && !self.health_failed && self.health_read.pending()
    }

    // A read asked for by the user, as opposed to one that only brings the list up to date.
    fn timeline_loading(&self) -> bool {
        self.timeline_read.pending() && !self.timeline_refreshing
    }

    fn load_timeline(&mut self) {
        if let Some(root) = self.dashboard_root.clone() {
            self.timeline_invalidated = false;
            self.timeline_refreshing = false;
            let query = self.timeline_query.clone();
            let read = self
                .timeline_stamp
                .before(&self.watch, &root, move |root| read_timeline(root, &query));
            self.timeline_read.start(read);
        }
    }

    fn open_timeline_detail(&mut self, detail: TimelineDetail) {
        match detail {
            TimelineDetail::Gmail(id) => self.open_message_from_timeline(id, detail),
            TimelineDetail::Photo(id) => self.open_photo_from_timeline(id, detail),
        }
    }

    fn return_to_timeline(&mut self, detail: TimelineDetail) {
        self.navigate_to(Screen::Timeline);
        self.timeline_focus = Some(detail);
        if self.timeline_invalidated || (self.timeline.is_none() && !self.timeline_read.pending()) {
            self.load_timeline();
        }
    }

    fn dashboard_content(&mut self, ui: &mut egui::Ui) {
        self.header(ui, "Visão geral");
        self.backup_actions(ui, &BackupChoice::DASHBOARD);
        self.dashboard_removal_card(ui);
        let has_vault = self.dashboard_root.is_some();
        let item_actions_enabled = has_vault && self.actions.save_copy_enabled() && !self.busy;
        let action = match &self.dashboard {
            DashboardState::NotLoaded => {
                message_card(
                    ui,
                    "Nenhum cofre aberto",
                    "Nenhum dado de cofre está carregado.",
                );
                None
            }
            DashboardState::Loading => {
                loading_card(ui);
                None
            }
            DashboardState::Unavailable => {
                message_card(
                    ui,
                    "Dados do cofre indisponíveis",
                    "Não foi possível ler o índice local. Verifique se a pasta selecionada contém um cofre L-Vault acessível.",
                );
                None
            }
            DashboardState::Loaded(data) => render_dashboard_data(
                ui,
                data,
                has_vault,
                item_actions_enabled,
                &mut self.resilience,
            ),
        };
        match action {
            Some(DashboardAction::OpenMedia(source)) => self.open_dashboard_media(ui, source),
            Some(DashboardAction::OpenGeneric(source)) => {
                if let Some(root) = self.dashboard_root.clone() {
                    self.actions.request_open_copy(root, source);
                    ui.ctx().request_repaint();
                }
            }
            Some(DashboardAction::SaveCopy(source)) => {
                if let Some(root) = self.dashboard_root.clone() {
                    self.actions.request_save_copy(root, source);
                    ui.ctx().request_repaint();
                }
            }
            Some(DashboardAction::Delete(stored)) => self.ask_removal(ui.ctx(), stored),
            None => {}
        }
    }

    fn open_dashboard_media(&mut self, ui: &mut egui::Ui, source: PathBuf) {
        let Some(root) = self.dashboard_root.clone() else {
            return;
        };
        match item_view::file_in_vault(&root, &source) {
            Ok(path) if crate::photos::is_media(&path) => {
                if (self.photos.open)(&path).is_err() {
                    self.actions.action_notice(
                        "Não foi possível abrir o arquivo no aplicativo padrão.".to_owned(),
                    );
                    ui.ctx().request_repaint();
                }
            }
            _ => {
                self.actions.action_notice(
                    "O arquivo não está mais disponível dentro do cofre.".to_owned(),
                );
                ui.ctx().request_repaint();
            }
        }
    }

    // The web buttons, their confirmation and what is running. Shown only for a vault that was read.
    fn backup_actions(&mut self, ui: &mut egui::Ui, choices: &[BackupChoice]) {
        let Some(root) = self.dashboard_root.clone() else {
            return;
        };
        if let Some(request) = &mut self.request {
            let mut answer = None;
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let title = format!("Iniciar {}?", request.choice.label());
                let response = ui.heading(&title);
                response.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &title));
                ui.label(format!("Cofre: {}", request.root.display()));
                ui.label(format!("Programa: {}", request.program.display()));
                ui.horizontal(|ui| {
                    let cancel = ui.button("Cancelar");
                    if std::mem::take(&mut request.focus) {
                        cancel.request_focus();
                    }
                    if cancel.clicked() || ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                        answer = Some(false);
                    } else if ui.button("Iniciar").clicked() {
                        answer = Some(true);
                    }
                });
            });
            if let Some(confirmed) = answer {
                let request = self.request.take();
                if let Some(request) = request.filter(|_| confirmed) {
                    self.start_backup(request);
                }
                ui.ctx().request_repaint();
            }
        } else if matches!(self.dashboard, DashboardState::Loaded(_)) {
            ui.horizontal_wrapped(|ui| {
                for &choice in choices {
                    let idle = self.running.is_none()
                        && self.preparing.is_none()
                        && self.starting.is_none();
                    let free = idle && !(self.busy && choice.is_backup());
                    if ui
                        .add_enabled(free, egui::Button::new(choice.label()))
                        .clicked()
                    {
                        self.notice = None;
                        self.preparing = Some((choice, root.clone()));
                        let program = self.program;
                        self.program_read.start(move || Ok(program()));
                        if !self.program_read.pending() {
                            self.preparing = None;
                        }
                        ui.ctx().request_repaint();
                    }
                }
            });
        }

        // What this window is doing, what else is going on and how the last routine ended are
        // separate facts: none of them hides another.
        let own = if let Some(running) = &self.running {
            let label = running.choice.label();
            Some(if running.root == root {
                format!("Em execução: {label}. Fechar a janela não interrompe.")
            } else {
                format!("{label} ainda está em execução em outro cofre.")
            })
        } else if let Some((choice, vault)) = &self.starting {
            let label = choice.label();
            // One start at a time: say why the buttons are off.
            Some(if *vault == root {
                format!("Iniciando: {label}…")
            } else {
                format!("{label} ainda está sendo iniciado em outro cofre.")
            })
        } else {
            self.preparing.as_ref().map(|(choice, _)| {
                format!("Procurando a linha de comando para {}…", choice.label())
            })
        };
        // A backup run here is the one going on; a check can run beside someone else's backup.
        let own_backup = self
            .running
            .as_ref()
            .is_some_and(|run| run.root == root && run.choice.is_backup());
        let busy = (self.busy && !own_backup).then(|| BUSY.to_owned());
        let ended = self
            .notice
            .as_ref()
            .filter(|(vault, _)| *vault == root)
            .map(|(_, notice)| notice.clone());
        // Only the dashboard has its own card for a vault that is not read yet.
        let missing = (self.screen == Screen::Backups)
            .then(|| match self.dashboard {
                DashboardState::Loading => Some(ACTIONS_LOADING),
                DashboardState::Unavailable => Some(ACTIONS_UNAVAILABLE),
                DashboardState::NotLoaded | DashboardState::Loaded(_) => None,
            })
            .flatten()
            .map(str::to_owned);
        for status in [missing, own, busy, ended].into_iter().flatten() {
            // Each its own id, so one appearing does not rename another.
            ui.push_id(&status, |ui| announced(ui, &status));
        }
        ui.add_space(16.0);
    }

    // Checking for another run and starting one both happen in the background.
    fn start_backup(&mut self, request: Request) {
        let Request {
            choice,
            root,
            program,
            ..
        } = request;
        let absolute = std::path::absolute(&root).unwrap_or_else(|_| root.clone());
        let launcher = self.launcher.clone();
        self.starting = Some((choice, root));
        self.launch_read.start(move || {
            // Checked again here: another run may have started while the question was open.
            Ok(if choice.is_backup() && backup_running(&absolute) {
                Started::Busy
            } else {
                match launcher(&program, &absolute, choice) {
                    Ok(done) => Started::Running(done),
                    Err(error) => Started::Failed(error.to_string()),
                }
            })
        });
        if !self.launch_read.pending() {
            self.not_started("o computador não conseguiu criar a tarefa");
        }
    }

    fn not_started(&mut self, error: &str) {
        if let Some((choice, root)) = self.starting.take() {
            let notice = format!(
                "Não foi possível iniciar {}: {error}. Confira a instalação da linha de comando \
                 do L-Vault.",
                choice.label()
            );
            self.notice = Some((root, notice));
        }
    }

    // Takes what the background search and start came back with.
    fn follow_start(&mut self, context: &egui::Context) {
        if let Some(found) = self.program_read.poll(context) {
            if let Some((choice, root)) = self.preparing.take() {
                match found.ok().flatten() {
                    Some(program) => {
                        self.request = Some(Request {
                            choice,
                            program,
                            root,
                            focus: true,
                        });
                    }
                    None => self.notice = Some((root, NO_PROGRAM.to_owned())),
                }
            }
        }
        if let Some(started) = self.launch_read.poll(context) {
            match started {
                Ok(Started::Running(done)) => {
                    if let Some((choice, root)) = self.starting.take() {
                        self.followed_at = Instant::now();
                        self.running = Some(Running { choice, root, done });
                    }
                }
                Ok(Started::Busy) => {
                    // Only the vault that was checked is busy.
                    if let Some((_, root)) = self.starting.take() {
                        self.busy |= self.dashboard_root.as_ref() == Some(&root);
                    }
                }
                Ok(Started::Failed(error)) => self.not_started(&error),
                Err(_) => self.not_started("a tarefa terminou sem resposta"),
            }
        }
    }

    // Publishes the end of a run and reads the runs again while one is going on.
    fn follow_runs(&mut self, context: &egui::Context) {
        self.follow_start(context);
        if let Some(result) = self.probe.poll(context) {
            let (busy, version) = result.unwrap_or((false, None));
            self.busy = busy;
            // What the probe saw decides what to read again.
            if let Some(root) = self.dashboard_root.clone() {
                if !matches!(self.dashboard, DashboardState::Loading) {
                    self.read_outdated(&root, version);
                }
            }
        }
        if let Some(running) = &self.running {
            let ended = match running.done.try_recv() {
                Ok(code) => Some(code),
                Err(TryRecvError::Disconnected) => Some(None),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(code) = ended {
                let label = running.choice.label();
                // The command line also exits with success when the run records failures.
                let notice = match code {
                    Some(0) => None,
                    Some(code) => Some(format!(
                        "{label} terminou com erro (código {code}). Veja o registro na pasta logs."
                    )),
                    None => Some(format!("{label} terminou sem informar o resultado.")),
                };
                let root = running.root.clone();
                self.running = None;
                // Look at once; what the run changed is found by its version.
                let now = Instant::now();
                self.followed_at = now.checked_sub(FOLLOW_INTERVAL).unwrap_or(now);
                self.notice = notice.map(|notice| (root, notice));
                context.request_repaint();
                return;
            }
        }
        // A run may be started elsewhere at any moment. A read that failed, as one can while a
        // backup writes the index, is tried again here too.
        let watching = !matches!(self.dashboard, DashboardState::Loading);
        if watching && self.followed_at.elapsed() >= FOLLOW_INTERVAL {
            self.followed_at = Instant::now();
            if let Some(root) = self.dashboard_root.clone() {
                // One probe at a time: a queued one would discard the result under way.
                if !self.probe.pending() {
                    self.start_probe(root);
                }
            }
        }
        if (watching && self.dashboard_root.is_some()) || self.running.is_some() {
            context.request_repaint_after(FOLLOW_INTERVAL);
        }
    }

    fn start_probe(&mut self, root: PathBuf) {
        let watch = self.watch.clone();
        self.probe
            .start(move || Ok((backup_running(&root), Some(watch.version(&root)))));
    }

    fn choose_root(&mut self, parent: &eframe::Frame) {
        if let Some(root) = rfd::FileDialog::new()
            .set_parent(parent)
            .set_title("Abrir cofre L-Vault")
            .pick_folder()
        {
            self.load_root(root);
        }
    }

    fn choose_create_root(&mut self, parent: &eframe::Frame) {
        if let Some(root) = rfd::FileDialog::new()
            .set_parent(parent)
            .set_title("Criar cofre L-Vault")
            .pick_folder()
        {
            self.creation.choose(root);
        }
    }

    fn choose_save_copy(&mut self, parent: &eframe::Frame) -> bool {
        let Some(request) = self.actions.take_save_request() else {
            return false;
        };
        if let Some(destination) = rfd::FileDialog::new()
            .set_parent(parent)
            .set_title("Salvar cópia do arquivo")
            .set_file_name(&request.file_name)
            .save_file()
        {
            self.actions.start_save_copy(request, destination);
        }
        true
    }

    fn reload_dashboard(&mut self) {
        if let Some(root) = self.dashboard_root.clone() {
            self.load_root(root);
        }
    }

    fn reload_after_delete(&mut self, vault: &Path, deleted_path: &str) {
        if self.dashboard_root.as_deref() != Some(vault) {
            return;
        }
        if self
            .message
            .as_ref()
            .and_then(|message| message.path.as_deref())
            == Some(deleted_path)
        {
            self.close_message();
        }
        let deleted_photo_is_open = self.photos.opened.is_some_and(|id| {
            self.photos
                .detail
                .as_ref()
                .is_some_and(|item| item.id == id && item.path == deleted_path)
        });
        if deleted_photo_is_open {
            self.photos.close();
        }
        self.tasks = Arc::default();
        let health = self.health_reader();
        self.load_root_with_preserved_items(vault.to_path_buf(), read_dashboard, health);
    }

    fn load_root(&mut self, root: PathBuf) {
        self.tasks = Arc::default();
        let health = self.health_reader();
        self.load_root_with(root, read_dashboard, health);
    }

    // The health read, sharing the task list asked for last.
    fn health_reader(
        &self,
    ) -> impl FnOnce(&Path) -> Result<HealthData, DashboardError> + Send + 'static {
        let (tasks, query) = (self.tasks.clone(), self.query_tasks);
        move |root: &Path| {
            read_health_with(root, || {
                tasks.get().cloned().or_else(|| {
                    let list = query()?;
                    Some(tasks.get_or_init(|| list).clone())
                })
            })
        }
    }

    // Everything asked about a vault is dropped here when another one is opened, so no background
    // result of the old one can be applied to the new one. A routine already being started or run
    // is the exception: it happens anyway, so it is kept under the vault it belongs to.
    fn leave_vault(&mut self) {
        self.actions.cancel_open_copy();
        if let Err(error) = self.temporary_copies.clear_session() {
            self.actions.action_notice(format!(
                "Não foi possível remover todas as cópias temporárias ao trocar de cofre: {error}. A limpeza será tentada na próxima abertura."
            ));
        }
        self.dashboard_read = Reader::new(self.dashboard_read.name);
        self.resilience.forget();
        self.health_read = Reader::new(self.health_read.name);
        self.settings_read = Reader::new(self.settings_read.name);
        self.settings_editor.forget();
        self.history_read = Reader::new(self.history_read.name);
        self.timeline_read = Reader::new(self.timeline_read.name);
        self.gmail_read = Reader::new(self.gmail_read.name);
        self.message_read = Reader::new(self.message_read.name);
        self.probe = Reader::new(self.probe.name);
        self.photos.leave();
        self.search.forget();
        self.creation.forget();
        self.program_read = Reader::new(self.program_read.name);
        self.watch = Watch::default();
        self.preparing = None;
        self.request = None;
        self.busy = false;
    }

    // The tests pass their own reads, to hold one while asking for another.
    fn load_root_with(
        &mut self,
        root: PathBuf,
        read_dashboard: impl FnOnce(&Path) -> Result<DashboardData, DashboardError> + Send + 'static,
        read_health: impl FnOnce(&Path) -> Result<HealthData, DashboardError> + Send + 'static,
    ) {
        self.load_root_with_item_policy(root, read_dashboard, read_health, false);
    }

    fn load_root_with_preserved_items(
        &mut self,
        root: PathBuf,
        read_dashboard: impl FnOnce(&Path) -> Result<DashboardData, DashboardError> + Send + 'static,
        read_health: impl FnOnce(&Path) -> Result<HealthData, DashboardError> + Send + 'static,
    ) {
        self.load_root_with_item_policy(root, read_dashboard, read_health, true);
    }

    fn load_root_with_item_policy(
        &mut self,
        root: PathBuf,
        read_dashboard: impl FnOnce(&Path) -> Result<DashboardData, DashboardError> + Send + 'static,
        read_health: impl FnOnce(&Path) -> Result<HealthData, DashboardError> + Send + 'static,
        preserve_open_items: bool,
    ) {
        let preserve_open_items =
            preserve_open_items && self.dashboard_root.as_ref() == Some(&root);
        if self.dashboard_root.as_ref().is_some_and(|old| *old != root) {
            self.leave_vault();
        }
        // Filters describe one vault's catalog; a refresh keeps them.
        if self.dashboard_root.as_ref() != Some(&root) {
            self.timeline_draft = TimelineQuery::default();
            self.timeline_query = TimelineQuery::default();
            self.timeline_focus = None;
            self.gmail_draft = GmailQuery::default();
            self.gmail_query = GmailQuery::default();
            self.transfers.forget_forms();
            self.upkeep.forget_question();
            self.actions.forget_questions();
            // A refresh of the same vault keeps the last reading until the new one arrives.
            self.settings = None;
            self.settings_old = false;
        }
        self.start_probe(root.clone());
        self.dashboard_root = Some(root.clone());
        self.health = None;
        self.history = None;
        self.history_failed = false;
        self.health_failed = false;
        self.health_retries = 0;
        self.dashboard_failed = false;
        self.timeline_failed = false;
        self.timeline_refreshing = false;
        self.settings_stamp = Stamp::default();
        self.settings_failed = false;
        self.timeline = None;
        self.timeline_invalidated = true;
        self.timeline_stamp = Stamp::default();
        if self.screen == Screen::Timeline {
            self.load_timeline();
        } else {
            self.timeline_read.queued = None;
        }
        if !preserve_open_items {
            self.close_message();
        }
        self.gmail = None;
        self.gmail_failed = false;
        self.gmail_requested = false;
        self.gmail_stamp = Stamp::default();
        if self.screen == Screen::Gmail {
            self.load_gmail();
        } else {
            self.gmail_read.queued = None;
        }
        if preserve_open_items {
            self.photos.refresh();
        } else {
            self.photos.forget();
        }
        if self.screen == Screen::Photos {
            self.load_photos();
        } else {
            self.photos.read.queued = None;
        }
        self.dashboard_stamp = Stamp::default();
        self.health_stamp = Stamp::default();
        self.history_stamp = Stamp::default();
        let settings = self
            .settings_stamp
            .before(&self.watch, &root, read_settings);
        self.settings_read.start(settings);
        let history = self.history_stamp.before(&self.watch, &root, read_history);
        self.history_read.start(history);
        let health = self.health_stamp.before(&self.watch, &root, read_health);
        self.health_read.start(health);
        let dashboard = self
            .dashboard_stamp
            .before(&self.watch, &root, read_dashboard);
        self.dashboard_read.start(dashboard);
        self.resilience
            .load(&self.watch, root.clone(), self.program);
        self.dashboard = if self.dashboard_read.pending() {
            DashboardState::Loading
        } else {
            DashboardState::Unavailable
        };
    }

    fn poll_reads(&mut self, context: &egui::Context) {
        self.follow_runs(context);
        if let Some(root) = self.creation.poll(context) {
            self.load_root(root);
            context.request_repaint();
        }
        self.search.poll(context);
        self.transfers.poll(context);
        self.data_clone.poll(context);
        self.upkeep.poll(context);
        if self.settings_editor.poll(context)
            && let Some(root) = self.dashboard_root.clone()
        {
            let read = self
                .settings_stamp
                .before(&self.watch, &root, read_settings);
            self.settings_read.start(read);
        }
        // A deleted file must leave every list, also where no watcher sees the index change.
        if let Some((vault, deleted_path)) = self.actions.poll(context) {
            self.reload_after_delete(&vault, &deleted_path);
        }
        if let Some(result) = self.actions.take_open_copy_result() {
            match result {
                Ok(path) => {
                    let message = if (self.photos.open)(&path).is_ok() {
                        "O arquivo foi aberto a partir de uma cópia temporária sem criptografia."
                    } else {
                        "Não foi possível abrir a cópia temporária no aplicativo padrão."
                    };
                    self.actions.action_notice(message.to_owned());
                }
                Err(message) => self.actions.action_notice(message),
            }
            context.request_repaint();
        }
        if let Some(result) = self.dashboard_read.poll(context) {
            self.dashboard_failed = result.is_err();
            self.dashboard_stamp.finish(result.is_ok());
            match result {
                Ok(data) => {
                    self.dashboard = DashboardState::Loaded(data);
                }
                // A failed refresh, as while a backup writes, keeps the numbers.
                Err(_) if matches!(self.dashboard, DashboardState::Loaded(_)) => {}
                Err(_) => self.dashboard = DashboardState::Unavailable,
            }
        }
        self.resilience.poll(context);
        if let Some(result) = self.health_read.poll(context) {
            self.health_failed = result.is_err();
            // A partial read counts as failed, and so is tried again, a few times only.
            let complete = match &result {
                Ok(health) if !health.protection.partial() => {
                    self.health_retries = 0;
                    true
                }
                Ok(_) if self.health_retries < PARTIAL_RETRIES => {
                    self.health_retries += 1;
                    false
                }
                Ok(_) => true,
                Err(_) => false,
            };
            self.health_stamp.finish(complete);
            self.health = result.ok().or_else(|| self.health.take());
        }
        if let Some(result) = self.history_read.poll(context) {
            self.history_failed = result.is_err();
            self.history_stamp.finish(result.is_ok());
            // The index can be locked for a moment during a backup; keep the list already shown.
            self.history = result.ok().or_else(|| self.history.take());
        }
        if let Some(result) = self.settings_read.poll(context) {
            // A file being written can be refused for a moment: a partial read stays outdated, so
            // it is tried again.
            let complete = result.as_ref().is_ok_and(|settings| {
                settings.config.is_some() && settings.password_configured.is_some()
            });
            self.settings_stamp.finish(complete);
            self.settings_failed = !complete;
            self.settings_old = result.is_err();
            if let Ok(mut read) = result {
                // What was read before stays in the place of what could not be read now.
                if let Some(shown) = self.settings.take() {
                    if read.config.is_none() && shown.config.is_some() {
                        read.config = shown.config;
                        self.settings_old = true;
                    }
                    if read.password_configured.is_none() && shown.password_configured.is_some() {
                        read.password_configured = shown.password_configured;
                        self.settings_old = true;
                    }
                }
                self.settings = Some(read);
            }
        }
        if let Some(result) = self.gmail_read.poll(context) {
            self.gmail_failed = result.is_err();
            self.gmail_stamp.finish(result.is_ok());
            // A failed refresh keeps the list, but the old one never stands for another request.
            let requested = std::mem::take(&mut self.gmail_requested);
            let old = self.gmail.take().filter(|_| !requested);
            self.gmail = result.ok().or(old);
        }
        if let Some(result) = self.message_read.poll(context)
            && self.opened.is_some()
        {
            self.message = result.ok();
        }
        self.photos.poll(context);
        if let Some(result) = self.timeline_read.poll(context) {
            let refreshing = std::mem::take(&mut self.timeline_refreshing);
            if !self.timeline_invalidated {
                self.timeline_failed = result.is_err();
                self.timeline_stamp.finish(result.is_ok());
                if !(refreshing && result.is_err()) {
                    self.timeline_reset_scroll = !refreshing && result.is_ok();
                    self.timeline = result.ok();
                }
            }
        }
    }

    // Reads again each screen that is behind the vault. The timeline waits until it is on screen.
    fn read_outdated(&mut self, root: &Path, version: Option<Version>) {
        if self.dashboard_stamp.outdated(version) && !self.dashboard_read.pending() {
            let read = self
                .dashboard_stamp
                .before(&self.watch, root, read_dashboard);
            self.dashboard_read.start(read);
        }
        if self.resilience.refresh_due(version) {
            self.resilience
                .load(&self.watch, root.to_path_buf(), self.program);
        }
        if self.health_stamp.outdated(version) && !self.health_read.pending() {
            let health = self.health_reader();
            let read = self.health_stamp.before(&self.watch, root, health);
            self.health_read.start(read);
        }
        if self.settings_stamp.outdated(version) && !self.settings_read.pending() {
            let read = self.settings_stamp.before(&self.watch, root, read_settings);
            self.settings_read.start(read);
        }
        if self.history_stamp.outdated(version) && !self.history_read.pending() {
            let read = self.history_stamp.before(&self.watch, root, read_history);
            self.history_read.start(read);
        }
        if self.screen == Screen::Gmail
            && self.gmail_stamp.outdated(version)
            && !self.gmail_read.pending()
        {
            self.load_gmail();
        }
        if self.screen == Screen::Photos
            && self.photos.stamp.outdated(version)
            && !self.photos.read.pending()
        {
            self.load_photos();
        }
        if self.screen == Screen::Timeline
            && !self.timeline_invalidated
            && self.timeline_stamp.outdated(version)
            && !self.timeline_read.pending()
        {
            self.load_timeline();
            self.timeline_refreshing = true;
        }
    }

    fn navigate_to(&mut self, screen: Screen) {
        if self.screen != screen {
            self.actions.removal.forget_question();
            self.actions.dismiss_open_copy_confirmation();
            self.actions.dismiss_notices();
            self.data_clone.forget_question();
            if self.screen == Screen::Settings {
                self.settings_editor.lock_secrets();
            }
            if screen != Screen::Timeline {
                self.timeline_focus = None;
            }
        }
        self.screen = screen;
    }

    fn navigation(&mut self, ui: &mut egui::Ui, height: f32) {
        ui.set_min_size(egui::vec2(NAVIGATION_WIDTH, height));
        ui.add_space(18.0);
        ui.label(egui::RichText::new("L-Vault").size(24.0).strong());
        ui.add_space(26.0);

        if ui
            .add_sized(
                [NAVIGATION_WIDTH - 28.0, NAVIGATION_BUTTON],
                egui::Button::new("Dashboard").selected(self.screen == Screen::Dashboard),
            )
            .clicked()
        {
            self.navigate_to(Screen::Dashboard);
        }

        if ui
            .add_sized(
                [NAVIGATION_WIDTH - 28.0, NAVIGATION_BUTTON],
                egui::Button::new("Saúde").selected(self.screen == Screen::Health),
            )
            .clicked()
        {
            self.navigate_to(Screen::Health);
            // A backup, drill or task may have changed since it was read; it stays on screen.
            if let Some(root) = self.dashboard_root.clone() {
                self.tasks = Arc::default();
                self.health_retries = 0;
                let health = self.health_reader();
                let read = self.health_stamp.before(&self.watch, &root, health);
                self.health_read.start(read);
            }
        }

        if ui
            .add_sized(
                [NAVIGATION_WIDTH - 28.0, NAVIGATION_BUTTON],
                egui::Button::new("Backups").selected(self.screen == Screen::Backups),
            )
            .clicked()
        {
            self.navigate_to(Screen::Backups);
        }

        if ui
            .add_sized(
                [NAVIGATION_WIDTH - 28.0, NAVIGATION_BUTTON],
                egui::Button::new("Gmail").selected(self.screen == Screen::Gmail),
            )
            .clicked()
        {
            self.navigate_to(Screen::Gmail);
            if self.gmail.is_none() && !self.gmail_read.pending() {
                self.gmail_failed = false;
                self.load_gmail();
            }
        }

        if ui
            .add_sized(
                [NAVIGATION_WIDTH - 28.0, NAVIGATION_BUTTON],
                egui::Button::new("Linha do tempo").selected(self.screen == Screen::Timeline),
            )
            .clicked()
        {
            self.navigate_to(Screen::Timeline);
            if self.timeline_invalidated
                || (self.timeline.is_none() && !self.timeline_read.pending())
            {
                self.load_timeline();
            }
        }

        if ui
            .add_sized(
                [NAVIGATION_WIDTH - 28.0, NAVIGATION_BUTTON],
                egui::Button::new("Fotos e vídeos").selected(self.screen == Screen::Photos),
            )
            .clicked()
        {
            self.navigate_to(Screen::Photos);
            if self.photos.data.is_none() && !self.photos.read.pending() {
                self.photos.failed = false;
                self.load_photos();
            }
        }

        if ui
            .add_sized(
                [NAVIGATION_WIDTH - 28.0, NAVIGATION_BUTTON],
                egui::Button::new("Relatórios").selected(self.screen == Screen::Reports),
            )
            .clicked()
        {
            self.navigate_to(Screen::Reports);
        }

        for (screen, label) in [
            (Screen::Restore, "Restaurar"),
            (Screen::Replica, "Réplica"),
            (Screen::DataClone, "Clone de dados"),
            (Screen::Maintenance, "Manutenção"),
        ] {
            if ui
                .add_sized(
                    [NAVIGATION_WIDTH - 28.0, NAVIGATION_BUTTON],
                    egui::Button::new(label).selected(self.screen == screen),
                )
                .clicked()
            {
                self.navigate_to(screen);
            }
        }

        if ui
            .add_sized(
                [NAVIGATION_WIDTH - 28.0, NAVIGATION_BUTTON],
                egui::Button::new("Configuração").selected(self.screen == Screen::Settings),
            )
            .clicked()
        {
            self.navigate_to(Screen::Settings);
            // Its files are not part of the vault's version, so opening the screen reads them.
            if let Some(root) = self.dashboard_root.clone() {
                let read = self
                    .settings_stamp
                    .before(&self.watch, &root, read_settings);
                self.settings_read.start(read);
            }
        }
    }
}

impl eframe::App for DesktopApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        egui::Frame::central_panel(ui.style()).show(ui, |ui| DesktopApp::ui(self, ui));
        if std::mem::take(&mut self.open_requested) {
            self.choose_root(frame);
            ui.ctx().request_repaint();
        }
        if std::mem::take(&mut self.create_requested) {
            self.choose_create_root(frame);
            ui.ctx().request_repaint();
        }
        if self.choose_save_copy(frame) {
            ui.ctx().request_repaint();
        }
        self.choose_destination(frame);
    }
}

// `None` when the thread could not be started.
fn spawn_read<T: Send + 'static>(
    name: &str,
    read: impl FnOnce() -> Result<T, DashboardError> + Send + 'static,
) -> Option<Read<T>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let _ = sender.send(read());
        })
        .ok()
        .map(|_| receiver)
}

// The result once the read has finished; a read that died counts as unreadable.
fn poll_read<T>(
    receiver: &mut Option<Read<T>>,
    context: &egui::Context,
) -> Option<Result<T, DashboardError>> {
    let result = match receiver.as_ref()?.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Disconnected) => Err(DashboardError::IndexUnreadable),
        Err(TryRecvError::Empty) => {
            context.request_repaint_after(Duration::from_millis(100));
            return None;
        }
    };
    *receiver = None;
    Some(result)
}

fn heading(ui: &mut egui::Ui, text: &'static str) {
    let response = ui.heading(text);
    response.widget_info(|| WidgetInfo::labeled(Role::Heading, true, text));
}

fn render_dashboard_data(
    ui: &mut egui::Ui,
    data: &DashboardData,
    actions_visible: bool,
    item_actions_enabled: bool,
    resilience: &mut ResilienceView,
) -> Option<DashboardAction> {
    heading(ui, "Indicadores do cofre");
    ui.add_space(12.0);
    let metrics = [
        ("E-mails no disco", data.stats.emails.to_string()),
        ("Anexos", data.stats.attachments.to_string()),
        ("Fotos", data.stats.photos.to_string()),
        ("Vídeos", data.stats.videos.to_string()),
        (
            "Armazenado",
            format!(
                "{:.2} GiB",
                data.stats.storage_bytes as f64 / 1_073_741_824.0
            ),
        ),
        ("Arquivos ausentes", data.stats.missing_files.to_string()),
    ];
    for row in metrics.chunks(3) {
        ui.columns(3, |columns| {
            for (column, (label, value)) in columns.iter_mut().zip(row.iter()) {
                metric(column, label, value.clone());
            }
        });
        ui.add_space(8.0);
    }

    resilience.show(ui);
    ui.add_space(24.0);
    heading(ui, "Arquivos recentes");
    ui.add_space(8.0);
    if data.recent_files.is_empty() {
        ui.label("Nenhum arquivo indexado no cofre.");
        return None;
    }

    let mut action = None;
    egui::ScrollArea::vertical()
        .max_height(ui.available_height())
        .show(ui, |ui| {
            for file in &data.recent_files {
                focusable_row(ui, &file.name, &file.name, |ui| {
                    ui.label(format!("{} · {}", file.source, file.media_type));
                    ui.label(format!("{:.2} MiB", file.size_bytes as f64 / 1_048_576.0));
                    ui.label(if file.exists { "No disco" } else { "Ausente" });
                    if actions_visible && file.exists {
                        let media = matches!(
                            file.media_type.to_ascii_lowercase().as_str(),
                            "photo" | "video"
                        ) && crate::photos::is_media(&file.file);
                        if media {
                            if item_view::open_default_button(ui, &file.name, item_actions_enabled)
                            {
                                action = Some(DashboardAction::OpenMedia(file.file.clone()));
                            }
                        } else {
                            if item_view::can_open_generic_file(&file.file)
                                && item_view::open_default_button(
                                    ui,
                                    &file.name,
                                    item_actions_enabled,
                                )
                            {
                                action = Some(DashboardAction::OpenGeneric(file.file.clone()));
                            }
                            if item_view::save_button(ui, &file.name, item_actions_enabled) {
                                action = Some(DashboardAction::SaveCopy(file.file.clone()));
                            }
                        }
                        if item_view::delete_button(ui, &file.name, item_actions_enabled) {
                            action = Some(DashboardAction::Delete(file.stored_path.clone()));
                        }
                    }
                });
            }
        });
    action
}

// A list row whose title takes focus, so the keyboard can walk and scroll the list. `spoken` is
// the title's accessible name: what a screen reader announces when the row takes focus.
fn focusable_row(
    ui: &mut egui::Ui,
    title: &str,
    spoken: &str,
    details: impl FnOnce(&mut egui::Ui),
) {
    let row = egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            let title = ui.add(
                egui::Label::new(egui::RichText::new(title).strong())
                    .sense(egui::Sense::focusable_noninteractive()),
            );
            title.widget_info(|| WidgetInfo::labeled(Role::Label, true, spoken));
            details(ui);
            title
        })
        .inner
    });
    if row.inner.gained_focus() {
        row.response.scroll_to_me(None);
    }
    if row.inner.has_focus() {
        ui.painter().rect_stroke(
            row.response.rect,
            ui.visuals().widgets.noninteractive.corner_radius,
            ui.visuals().selection.stroke,
            egui::StrokeKind::Inside,
        );
    }
    ui.add_space(4.0);
}

fn message_card(ui: &mut egui::Ui, title: &'static str, message: &str) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        heading(ui, title);
        ui.add_space(6.0);
        ui.label(message);
    });
}

// A status message that screen readers announce when it appears or changes.
fn announced(ui: &mut egui::Ui, text: &str) {
    let response = ui.label(text);
    response.widget_info(|| WidgetInfo::labeled(Role::Status, true, text));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_live(egui::accesskit::Live::Polite);
    });
}

fn loading_card(ui: &mut egui::Ui) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        announced(ui, "Carregando dados do cofre…");
        ui.spinner();
    });
}

fn render_health(ui: &mut egui::Ui, health: &HealthData) {
    let checks = health.checks();
    let pending = checks.iter().filter(|check| !check.ok).count();
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Replica content and the clone are not checked, so never say "healthy".
            if pending == 0 {
                heading(ui, "Avaliação parcial: verificações em dia");
            } else {
                heading(ui, "Atenção necessária");
                ui.label(format!("{pending} verificação(ões) pedem atenção."));
            }
            ui.add_space(12.0);
            for check in &checks {
                let status = if check.ok { "OK" } else { "Atenção" };
                let spoken = format!("{}: {status}. {}", check.name, check.detail);
                focusable_row(ui, check.name, &spoken, |ui| {
                    ui.label(status);
                    ui.label(&check.detail);
                });
            }

            ui.add_space(20.0);
            heading(ui, "Indicadores");
            ui.add_space(8.0);
            for (name, value) in [
                (
                    "Arquivos no índice",
                    format!(
                        "{} · {:.2} GiB",
                        health.indexed_files,
                        health.indexed_bytes as f64 / 1_073_741_824.0
                    ),
                ),
                (
                    "Grupos duplicados",
                    format!(
                        "{} · {:.2} MiB estimados",
                        health.duplicate_groups,
                        health.duplicate_bytes as f64 / 1_048_576.0
                    ),
                ),
                (
                    "Erros de importação (7 dias)",
                    health.import_errors.to_string(),
                ),
                (
                    "Execuções interrompidas ou em andamento antigas (12 h+ ou sem horário legível)",
                    health.stale_runs.to_string(),
                ),
            ] {
                focusable_row(ui, name, &format!("{name}: {value}"), |ui| {
                    ui.label(value);
                });
            }

            ui.add_space(20.0);
            heading(ui, "Execuções registradas");
            ui.add_space(8.0);
            if health.runs.is_empty() {
                ui.label("Nenhuma execução registrada.");
            }
            for run in &health.runs {
                let spoken = format!(
                    "{}: {} · {}, {}, {}",
                    run.label, run.source, run.mode, run.status, run.started_at
                );
                focusable_row(ui, run.label, &spoken, |ui| {
                    ui.label(format!("{} · {}", run.source, run.mode));
                    ui.label(&run.status);
                    ui.label(&run.started_at);
                });
            }

            ui.add_space(20.0);
            heading(ui, "Origem dos arquivos indexados");
            ui.add_space(8.0);
            if health.sources.is_empty() {
                ui.label("Nenhum arquivo no índice.");
            }
            for (index, total) in health.sources.iter().enumerate() {
                let name = excerpt(&total.source);
                let value = format!(
                    "{} arquivo(s) · {:.2} MiB",
                    total.files,
                    total.bytes as f64 / 1_048_576.0
                );
                focusable_row(ui, &name, &format!("{name}: {value}"), |ui| {
                    ui.label(&value);
                });
                if is_long(&total.source) {
                    full_text(
                        ui,
                        &format!("Nome completo da origem {}", index + 1),
                        "Copiar nome da origem",
                        &total.source,
                    );
                }
            }

            ui.add_space(20.0);
            heading(ui, "Réplica de arquivos");
            ui.add_space(8.0);
            render_replica(ui, &health.protection.replica);

            ui.add_space(20.0);
            heading(ui, "Ainda não avaliado nesta versão");
            ui.add_space(8.0);
            // Focusable, or the keyboard never scrolls down to what is missing from the screen.
            let missing = "Conferência dos arquivos da réplica e clone de dados.";
            focusable_row(ui, missing, missing, |_| {});
        });
}

fn render_replica(ui: &mut egui::Ui, replica: &Replica) {
    let (value, note) = match replica {
        Replica::NotConfigured => (
            "Não configurada".to_owned(),
            "Nenhum destino de réplica de arquivos foi configurado.".to_owned(),
        ),
        Replica::NotChecked(destination) => (
            destination.clone(),
            "Não verificada: rede, atalho ou sem acesso".to_owned(),
        ),
        Replica::Unavailable(destination) => (
            destination.clone(),
            "Destino configurado, manifesto indisponível".to_owned(),
        ),
        Replica::Recorded {
            destination,
            situation,
            date,
            ..
        } => (
            destination.clone(),
            format!(
                "Registrada como: {situation}, {}.",
                date.as_ref().map_or_else(
                    || "sem data legível".to_owned(),
                    |date| format!("em {date} (UTC ou fuso registrado)")
                )
            ),
        ),
        Replica::Unreadable => (
            "Indisponível".to_owned(),
            "Não foi possível ler a configuração ou o manifesto".to_owned(),
        ),
    };
    setting_row(ui, "réplica", "Situação da réplica", &value, &note);
}

// A named value; what does not fit a row is offered in full below it.
fn setting_row(ui: &mut egui::Ui, id: &str, name: &str, value: &str, note: &str) {
    let title = excerpt(name);
    let shown = excerpt(value);
    // The reader cuts what is too long, and only a cut value is longer than the limit.
    let cut = [name, value]
        .iter()
        .any(|text| text.contains('…') && text.chars().count() > TEXT_LIMIT);
    let warning = if cut { CUT_TEXT } else { "" };
    let spoken = if note.is_empty() {
        format!("{title}: {shown}{warning}")
    } else {
        format!("{title}: {shown}. {note}{warning}")
    };
    focusable_row(ui, &title, &spoken, |ui| {
        ui.label(&shown);
        if !note.is_empty() {
            ui.label(note);
        }
        if cut {
            ui.label(CUT_TEXT);
        }
    });
    if is_long(name) || is_long(value) {
        let (details, copy) = if cut {
            (
                format!("Início do texto cortado de {id}"),
                format!("Copiar só o início de {id}"),
            )
        } else {
            (format!("Texto completo de {id}"), format!("Copiar {id}"))
        };
        full_text(ui, &details, &copy, &format!("{name}\n{value}"));
    }
}

fn folder_note(state: FolderState) -> &'static str {
    match state {
        FolderState::Found => "Encontrada",
        FolderState::Missing => "Ausente",
        FolderState::NotChecked => "Não verificada: rede, caminho relativo, atalho ou sem acesso",
    }
}

fn folder_row(ui: &mut egui::Ui, id: &str, name: &str, folder: &Folder) {
    setting_row(ui, id, name, &folder.path, folder_note(folder.state));
}

fn render_settings(ui: &mut egui::Ui, settings: &SettingsData) {
    egui::ScrollArea::vertical()
        .id_salt("settings")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            heading(ui, "Acesso do painel web");
            ui.add_space(8.0);
            let password = match settings.password_configured {
                Some(true) => "Configurado",
                Some(false) => "Configuração manual necessária",
                None => "Não verificado",
            };
            setting_row(ui, "senha", "Senha", password, "");
            if let Some(config) = &settings.config {
                render_config(ui, config);
            } else {
                ui.add_space(20.0);
                message_card(
                    ui,
                    "Arquivo de configuração não lido",
                    "O config/config.yaml do cofre não pôde ser entendido ou é um atalho. Nenhum \
                     valor padrão é mostrado no lugar.",
                );
            }
            ui.add_space(20.0);
            heading(ui, "Entrada do cofre");
            ui.add_space(8.0);
            folder_row(ui, "entrada", "Inbox Google Takeout", &settings.inbox);
        });
}

fn render_config(ui: &mut egui::Ui, config: &ConfigData) {
    let address = format!("{}:{}", config.host, config.port);
    setting_row(ui, "rede", "Rede", &address, "");
    let lan = if config.allow_lan {
        "Permitida"
    } else {
        "Não permitida"
    };
    setting_row(
        ui,
        "acesso pela rede local",
        "Acesso pela rede local",
        lan,
        "",
    );
    setting_row(
        ui,
        "certificado TLS",
        "Certificado TLS",
        if config.tls_certfile.is_empty() {
            "Não configurado"
        } else {
            &config.tls_certfile
        },
        "",
    );
    setting_row(
        ui,
        "chave TLS",
        "Chave TLS",
        if config.tls_keyfile.is_empty() {
            "Não configurado"
        } else {
            &config.tls_keyfile
        },
        "",
    );

    ui.add_space(20.0);
    heading(ui, "Gmail");
    ui.add_space(8.0);
    let gmail = if config.gmail_api_enabled {
        "API habilitada"
    } else {
        "API desabilitada"
    };
    setting_row(ui, "Gmail", "API do Gmail", gmail, "");
    setting_row(
        ui,
        "credenciais Gmail",
        "Arquivo de credenciais Gmail",
        &config.gmail_credentials_file,
        "",
    );
    setting_row(
        ui,
        "token Gmail",
        "Arquivo de token Gmail",
        &config.gmail_token_file,
        "",
    );

    ui.add_space(20.0);
    heading(ui, "Fontes do Takeout");
    ui.add_space(8.0);
    let source_sync = if config.source_sync_enabled {
        "Habilitada"
    } else {
        "Desabilitada"
    };
    setting_row(
        ui,
        "sincronização automática do Takeout",
        "Sincronização automática",
        source_sync,
        "",
    );
    if config.sources.is_empty() {
        ui.label("Nenhuma fonte configurada.");
    }
    for (index, folder) in config.sources.iter().enumerate() {
        let name = format!("Fonte {}", index + 1);
        folder_row(ui, &format!("fonte {}", index + 1), &name, folder);
    }
    if config.more_sources > 0 {
        ui.label(format!(
            "Mais {} fonte(s) não mostrada(s).",
            config.more_sources
        ));
    }

    ui.add_space(20.0);
    heading(ui, "Busca no conteúdo");
    ui.add_space(8.0);
    let text_index = if config.text_index_enabled {
        "Ativada"
    } else {
        "Desativada"
    };
    setting_row(
        ui,
        "indexação de texto",
        "Indexação de texto",
        text_index,
        "",
    );

    ui.add_space(20.0);
    heading(ui, "Agendamento configurado");
    ui.add_space(8.0);
    let enabled_tasks = config.tasks.iter().filter(|task| task.enabled);
    if !config.tasks.iter().any(|task| task.enabled) {
        ui.label("Nenhuma tarefa habilitada na configuração.");
    }
    for (index, task) in enabled_tasks.enumerate() {
        let when = if task.frequency == "weekly" && !task.days.is_empty() {
            format!(
                "{} às {} ({})",
                task.frequency,
                task.time,
                task.days.join(", ")
            )
        } else {
            format!("{} às {}", task.frequency, task.time)
        };
        setting_row(ui, &format!("tarefa {}", index + 1), &task.name, &when, "");
    }
    if config.more_tasks > 0 {
        ui.label(format!(
            "Mais {} tarefa(s) não mostrada(s).",
            config.more_tasks
        ));
    }
}

fn render_backups(ui: &mut egui::Ui, history: &HistoryData) {
    egui::ScrollArea::vertical()
        .id_salt("backups")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            heading(ui, "Execuções recentes");
            ui.add_space(8.0);
            if history.runs.is_empty() {
                ui.label("Nenhuma execução registrada.");
            }
            for run in history.runs.iter().take(RECENT_RUN_LIMIT) {
                let title = run_title(run);
                let status = format!("Situação: {}", run.status);
                let times = run_times(run);
                let spoken = format!("{title}. {status}. {times}");
                focusable_row(ui, &title, &spoken, |ui| {
                    ui.label(&status);
                    ui.label(&times);
                });
            }
        });
}

fn render_reports(ui: &mut egui::Ui, history: &HistoryData) {
    egui::ScrollArea::vertical()
        .id_salt("reports")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            heading(ui, "Histórico de execuções");
            ui.add_space(8.0);
            if history.runs.is_empty() {
                ui.label("Nenhuma execução registrada.");
            }
            for run in &history.runs {
                let title = run_title(run);
                let status = format!("Situação: {}", run.status);
                let times = run_times(run);
                let counts = format!(
                    "Importados: {} · Duplicados ignorados: {} · Falhas: {} · Adicionado: {:.2} MiB",
                    run.imported,
                    run.duplicates,
                    run.failed,
                    run.storage_added as f64 / 1_048_576.0
                );
                let mut warnings: Vec<String> = run
                    .warnings
                    .iter()
                    .take(WARNING_LIMIT)
                    .map(|warning| format!("Aviso: {}", excerpt(warning)))
                    .collect();
                let hidden = run.warnings.len().saturating_sub(WARNING_LIMIT);
                if hidden > 0 {
                    warnings.push(format!("Mais {hidden} aviso(s)."));
                }
                let spoken = format!(
                    "{title}. {status}. {times}. {counts}. {}",
                    warnings.join(" ")
                );
                focusable_row(ui, &title, &spoken, |ui| {
                    ui.label(&status);
                    ui.label(&times);
                    // Own lines, so a figure is never wrapped away from its unit.
                    ui.end_row();
                    ui.label(&counts);
                    for warning in &warnings {
                        ui.end_row();
                        ui.label(warning);
                    }
                });
                if hidden > 0 || run.warnings.iter().any(|warning| is_long(warning)) {
                    full_text(
                        ui,
                        &format!("Todos os avisos da execução {}", run.id),
                        "Copiar avisos",
                        &run.warnings.join("\n"),
                    );
                }
            }

            ui.add_space(20.0);
            heading(ui, "Erros recentes");
            ui.add_space(8.0);
            if history.errors.is_empty() {
                ui.label("Nenhum erro recente registrado.");
            }
            for (index, error) in history.errors.iter().enumerate() {
                let title = format!("Erro {}: {}", index + 1, or_unknown(&error.source));
                let item = or_unknown(&error.item);
                let (short_item, message) = (excerpt(item), excerpt(&error.error));
                let spoken = format!("{title}. {short_item}. {message}");
                focusable_row(ui, &title, &spoken, |ui| {
                    ui.label(&short_item);
                    ui.label(&message);
                });
                if is_long(item) || is_long(&error.error) {
                    full_text(
                        ui,
                        &format!("Detalhes completos do erro {}", index + 1),
                        "Copiar caminho e mensagem",
                        &format!("{item}\n{}", error.error),
                    );
                }
            }
        });
}

fn is_long(text: &str) -> bool {
    text.chars().nth(EXCERPT_LIMIT).is_some()
}

// A traceback or a huge path must not take over the list.
fn excerpt(text: &str) -> String {
    match text.char_indices().nth(EXCERPT_LIMIT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

// What an excerpt left out: opened from the keyboard, then read or copied.
fn full_text(ui: &mut egui::Ui, title: &str, copy: &str, text: &str) {
    let details = ui.collapsing(title, |ui| {
        let button = ui.button(copy);
        if button.gained_focus() {
            button.scroll_to_me(None);
        }
        if button.clicked() {
            ui.ctx().copy_text(text.to_owned());
        }
        ui.label(text);
    });
    if details.header_response.gained_focus() {
        details.header_response.scroll_to_me(None);
    }
    ui.add_space(4.0);
}

// The id keeps two runs of the same kind apart.
fn run_title(run: &HistoryRun) -> String {
    format!("Execução {}: {} · {}", run.id, run.source, run.mode)
}

fn run_times(run: &HistoryRun) -> String {
    format!(
        "Início: {} · Fim: {}",
        run.started_at,
        run.finished_at.as_deref().unwrap_or("não registrado")
    )
}

fn or_unknown(text: &str) -> &str {
    if text.is_empty() {
        "não informado"
    } else {
        text
    }
}

fn source_name(source: &str) -> &str {
    match source {
        "gmail" => "Gmail",
        "photos" => "Fotos",
        other => other,
    }
}

fn media_name(media_type: &str) -> &str {
    match media_type {
        "email" => "E-mail",
        "photo" => "Foto",
        "video" => "Vídeo",
        other => other,
    }
}

// The filter form. Returns the query to apply when the user asks for one.
fn timeline_filters(
    ui: &mut egui::Ui,
    draft: &mut TimelineQuery,
    data: &TimelineData,
    focus: bool,
) -> Option<TimelineQuery> {
    let mut submitted = false;
    egui::Grid::new("timeline-filters")
        .num_columns(4)
        .spacing([12.0, 8.0])
        .show(ui, |ui| {
            choice(
                ui,
                "Fonte",
                "Todas as fontes",
                &mut draft.source,
                &data.sources,
                source_name,
            );
            choice(
                ui,
                "Tipo de mídia",
                "Todos os tipos",
                &mut draft.media_type,
                &data.media_types,
                media_name,
            );
            ui.end_row();
            submitted |= field(ui, "Data inicial", "AAAA-MM-DD", &mut draft.date_from);
            submitted |= field(ui, "Data final", "AAAA-MM-DD", &mut draft.date_to);
            ui.end_row();
            submitted |= field(ui, "Pessoa ou e-mail exato", "", &mut draft.person);
            if data.location_available || !draft.location.trim().is_empty() {
                submitted |= field(ui, "Localização", "", &mut draft.location);
            }
            ui.end_row();
        });
    ui.add_space(8.0);

    let problem = draft.problem();
    let mut cleared = false;
    ui.horizontal_wrapped(|ui| {
        let filter = ui.add_enabled(problem.is_none(), egui::Button::new("Filtrar"));
        let clear = ui.button("Limpar");
        if focus {
            // A draft with a problem disables "Filtrar".
            let target = if problem.is_none() { &filter } else { &clear };
            target.request_focus();
        }
        submitted |= filter.clicked();
        cleared = clear.clicked();
        if let Some(problem) = problem {
            announced(ui, problem);
        }
    });

    if cleared {
        *draft = TimelineQuery::default();
        return Some(TimelineQuery::default());
    }
    // A new filter starts again at the first page; the draft never carries a page.
    (submitted && problem.is_none()).then(|| draft.clone())
}

fn choice(
    ui: &mut egui::Ui,
    label: &str,
    everything: &str,
    value: &mut String,
    options: &[String],
    name: fn(&str) -> &str,
) {
    let label = ui.label(label);
    let shown = if value.is_empty() {
        everything
    } else {
        name(value)
    };
    egui::ComboBox::from_id_salt(label.id)
        .width(160.0)
        .selected_text(shown.to_owned())
        .show_ui(ui, |ui| {
            ui.selectable_value(value, String::new(), everything);
            for option in options {
                ui.selectable_value(value, option.clone(), name(option));
            }
        })
        .response
        .labelled_by(label.id);
}

// A labelled text filter; true when Enter was pressed in it.
fn field(ui: &mut egui::Ui, label: &str, hint: &str, value: &mut String) -> bool {
    let label = ui.label(label);
    let weak_text_color = ui.visuals().weak_text_color;
    if !hint.is_empty() {
        // Keep format hints at the theme's normal text contrast.
        let text_color = ui.visuals().text_color();
        ui.visuals_mut().weak_text_color = Some(text_color);
    }
    // A grid column holding only text fields would otherwise squeeze them to its minimum width.
    let response = ui
        .add_sized(
            [160.0, ui.spacing().interact_size.y],
            egui::TextEdit::singleline(value).hint_text(hint),
        )
        .labelled_by(label.id);
    ui.visuals_mut().weak_text_color = weak_text_color;
    response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter))
}

// The range shown and the page buttons. Returns the page the user asked for.
fn page_bar(
    ui: &mut egui::Ui,
    (total, page, shown, size): (usize, usize, usize, usize),
    available: bool,
) -> Option<usize> {
    if total == 0 {
        return None;
    }
    let first = (page - 1) * size + 1;
    let last = first + shown - 1;
    let pages = total.div_ceil(size);
    let mut wanted = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("Itens {first}-{last} de {total}"));
        let previous = timeline_page_button(ui, "Página anterior", available, page > 1);
        ui.label(format!("Página {page} de {pages}"));
        let next = timeline_page_button(ui, "Próxima página", available, page < pages);
        // At an end of the list the focused button stops working; the other one takes over.
        if available && page <= 1 && previous.lost_focus() {
            next.request_focus();
        }
        if available && page >= pages && next.lost_focus() {
            previous.request_focus();
        }
        if previous.clicked() {
            wanted = Some(page - 1);
        }
        if next.clicked() {
            wanted = Some(page + 1);
        }
    });
    wanted
}

fn timeline_page_button(
    ui: &mut egui::Ui,
    label: &'static str,
    available: bool,
    can_change_page: bool,
) -> egui::Response {
    if available {
        return ui.add_enabled(can_change_page, egui::Button::new(label));
    }

    let visuals = ui.visuals().widgets.inactive;
    let alpha = ui.visuals().disabled_alpha;
    let text_color = visuals.fg_stroke.color.gamma_multiply(alpha);
    let border = egui::Stroke::new(
        visuals.bg_stroke.width,
        visuals.bg_stroke.color.gamma_multiply(alpha),
    );
    let response = ui.add(
        egui::Button::new(egui::RichText::new(label).color(text_color))
            .sense(egui::Sense::focusable_noninteractive())
            .fill(visuals.bg_fill.gamma_multiply(alpha))
            .stroke(border),
    );
    response.widget_info(|| WidgetInfo::labeled(Role::Button, false, label));
    response
}

fn timeline_has_target(data: &TimelineData, target: TimelineDetail) -> bool {
    data.items.iter().any(|item| {
        item.detail == Some(target) || item.copies.iter().any(|copy| copy.detail == Some(target))
    })
}

fn timeline_list(
    ui: &mut egui::Ui,
    data: &TimelineData,
    reset_scroll: bool,
    focus: &mut Option<TimelineDetail>,
) -> Option<TimelineDetail> {
    if data.items.is_empty() {
        ui.label("Nenhum evento disponível para estes filtros.");
        return None;
    }
    let mut open = None;
    let scroll_area = egui::ScrollArea::vertical()
        // Each page starts at its top.
        .id_salt(("timeline", data.page))
        .auto_shrink([false, false]);
    // The id contains only the page, so a new list must reset its stored offset once.
    let scroll_area = if reset_scroll {
        scroll_area.vertical_scroll_offset(0.0)
    } else {
        scroll_area
    };
    scroll_area.show(ui, |ui| {
        let mut shown_day: Option<Option<(String, bool)>> = None;
        for (index, item) in data.items.iter().enumerate() {
            let day = item
                .timestamp
                .as_ref()
                .map(|time| (time.group_day(), time.has_time));
            if shown_day.as_ref() != Some(&day) {
                ui.add_space(8.0);
                let text = day.as_ref().map_or_else(
                    || "Data não identificada".to_owned(),
                    |(day, has_time)| {
                        if *has_time {
                            format!("{day} UTC")
                        } else {
                            day.clone()
                        }
                    },
                );
                let response = ui.heading(&text);
                response.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &text));
                shown_day = Some(day);
            }
            ui.push_id(index, |ui| {
                if let Some(detail) = timeline_event(ui, item, focus) {
                    open = Some(detail);
                }
            });
        }
    });
    open
}

fn timeline_open_button(
    ui: &mut egui::Ui,
    media_type: &str,
    name: &str,
    detail: TimelineDetail,
    archived_copy: bool,
    focus: &mut Option<TimelineDetail>,
) -> bool {
    let button = ui.button("Abrir");
    let action = if archived_copy {
        "Abrir cópia arquivada"
    } else {
        match media_type {
            "email" => "Abrir e-mail",
            "video" => "Abrir vídeo",
            "photo" => "Abrir foto",
            _ => "Abrir item",
        }
    };
    let spoken = format!("{action}: {name}");
    button.widget_info(|| WidgetInfo::labeled(Role::Button, true, &spoken));
    if *focus == Some(detail) {
        *focus = None;
        button.request_focus();
    }
    if button.gained_focus() {
        button.scroll_to_me(None);
    }
    button.clicked()
}

fn timeline_event(
    ui: &mut egui::Ui,
    item: &TimelineItem,
    focus: &mut Option<TimelineDetail>,
) -> Option<TimelineDetail> {
    let when = item.timestamp.as_ref().map_or_else(
        || "Data não identificada".to_owned(),
        |time| {
            if time.has_time {
                time.value.clone()
            } else {
                time.value.get(..10).unwrap_or(&time.value).to_owned()
            }
        },
    );
    let kind = format!("{} · {when}", media_name(&item.media_type));
    let mut spoken = format!("{}. {kind}", item.title);
    if !item.summary.is_empty() {
        spoken.push_str(". ");
        spoken.push_str(&item.summary);
    }
    spoken.push('.');
    let mut open = None;
    focusable_row(ui, &item.title, &spoken, |ui| {
        ui.label(&kind);
        if !item.summary.is_empty() {
            ui.label(&item.summary);
        }
        if let Some(detail) = item.detail
            && timeline_open_button(ui, &item.media_type, &item.title, detail, false, focus)
        {
            open = Some(detail);
        }
    });
    if !item.copies.is_empty() {
        let title = format!("Outras cópias arquivadas ({})", item.copies.len());
        let focus_copy =
            focus.is_some_and(|target| item.copies.iter().any(|copy| copy.detail == Some(target)));
        let copies = egui::CollapsingHeader::new(title)
            .open(focus_copy.then_some(true))
            .show(ui, |ui| {
                for copy in &item.copies {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(&copy.title);
                        if let Some(detail) = copy.detail
                            && timeline_open_button(
                                ui,
                                &item.media_type,
                                &copy.title,
                                detail,
                                true,
                                focus,
                            )
                        {
                            open = Some(detail);
                        }
                    });
                }
            });
        if copies.header_response.gained_focus() {
            copies.header_response.scroll_to_me(None);
        }
    }
    open
}

fn metric(ui: &mut egui::Ui, label: &'static str, value: String) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_size(egui::vec2(132.0, 60.0));
        ui.vertical_centered(|ui| {
            ui.label(egui::RichText::new(value).size(22.0).strong());
            ui.label(label);
        });
    });
}

// The path is one argument of the system's file manager.
#[cfg(windows)]
fn show_in_folder(path: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt as _;

    let windows = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|folder| folder.is_absolute())
        .ok_or(std::io::ErrorKind::NotFound)?;
    // A Windows file name cannot hold a quote, so the quoting cannot be broken out of.
    std::process::Command::new(windows.join("explorer.exe"))
        .raw_arg(format!("/select,\"{}\"", path.display()))
        .spawn()
        .map(drop)
}

#[cfg(not(windows))]
fn show_in_folder(_: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

fn gmail_filters(ui: &mut egui::Ui, draft: &mut GmailQuery, focus: bool) -> Option<GmailQuery> {
    let mut submitted = false;
    egui::Grid::new("gmail-filters")
        .num_columns(4)
        .spacing([12.0, 8.0])
        .show(ui, |ui| {
            submitted |= field(ui, "Buscar", "Assunto ou remetente", &mut draft.text);
            submitted |= field(ui, "Remetente", "", &mut draft.sender);
            ui.end_row();
            submitted |= field(ui, "Data inicial", "AAAA-MM-DD", &mut draft.date_from);
            submitted |= field(ui, "Data final", "AAAA-MM-DD", &mut draft.date_to);
            ui.end_row();
        });
    ui.checkbox(&mut draft.with_attachments, "Com anexos");
    ui.add_space(8.0);

    let problem = draft.problem();
    let mut cleared = false;
    ui.horizontal_wrapped(|ui| {
        let filter = ui.add_enabled(problem.is_none(), egui::Button::new("Filtrar"));
        let clear = ui.button("Limpar");
        if focus {
            // A draft with a problem disables "Filtrar".
            let target = if problem.is_none() { &filter } else { &clear };
            target.request_focus();
        }
        submitted |= filter.clicked();
        cleared = clear.clicked();
        if let Some(problem) = problem {
            announced(ui, problem);
        }
    });

    if cleared {
        *draft = GmailQuery::default();
        return Some(GmailQuery::default());
    }
    (submitted && problem.is_none()).then(|| draft.clone())
}

fn or_else<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text.is_empty() { fallback } else { text }
}

// Names one e-mail for deletion, so repeated subjects and senders still tell messages apart.
fn email_name(subject: &str, sender: &str, date: &str) -> String {
    format!(
        "{}, de {}, {}",
        or_else(subject, "(sem assunto)"),
        or_else(sender, "(remetente desconhecido)"),
        or_else(date, "Data não identificada")
    )
}

// Returns the message the user asked to open, and the stored path and name of the one to delete.
fn gmail_list(
    ui: &mut egui::Ui,
    data: &GmailData,
    focus: &mut Option<i64>,
    removable: bool,
) -> (Option<i64>, Option<(String, String)>) {
    if data.items.is_empty() {
        ui.label("Nenhum e-mail encontrado com esses filtros.");
        return (None, None);
    }
    let mut open = None;
    let mut remove = None;
    egui::ScrollArea::vertical()
        .id_salt(("gmail", data.page))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for item in &data.items {
                let sender = or_else(&item.sender, "(remetente desconhecido)");
                let subject = or_else(&item.subject, "(sem assunto)");
                let mut notes = or_else(&item.date, "Data não identificada").to_owned();
                if item.attachments > 0 {
                    notes += &format!(" · {} anexo(s)", item.attachments);
                }
                if !item.exists {
                    notes += " · Arquivo ausente";
                }
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(egui::RichText::new(subject).strong());
                    ui.label(sender);
                    if !item.snippet.is_empty() {
                        ui.label(excerpt(&item.snippet));
                    }
                    ui.label(&notes);
                    ui.horizontal(|ui| {
                        let button = ui.button("Abrir mensagem");
                        let spoken = format!("Abrir mensagem: {subject}, de {sender}, {notes}");
                        button.widget_info(|| WidgetInfo::labeled(Role::Button, true, &spoken));
                        let returning = focus.take_if(|id| *id == item.id).is_some();
                        if returning {
                            button.request_focus();
                        }
                        if returning || button.gained_focus() {
                            button.scroll_to_me(None);
                        }
                        if button.clicked() {
                            open = Some(item.id);
                        }
                        let name = email_name(&item.subject, &item.sender, &item.date);
                        if let Some(path) = &item.path
                            && item_view::delete_button(ui, &name, removable)
                        {
                            remove = Some((path.clone(), name));
                        }
                    });
                });
                ui.add_space(4.0);
            }
        });
    (open, remove)
}

// A button that asks for one archived file to be shown; the name keeps the buttons apart.
fn reveal_button(ui: &mut egui::Ui, name: &str) -> bool {
    let button = ui.button("Mostrar na pasta");
    let spoken = format!("Mostrar na pasta: {name}");
    button.widget_info(|| WidgetInfo::labeled(Role::Button, true, &spoken));
    if button.gained_focus() {
        button.scroll_to_me(None);
    }
    button.clicked()
}

const CUT_NOTICE: &str = "O arquivo é grande demais e só o começo foi lido; o texto pode estar \
                          incompleto ou faltar. Confira o original.";
const UNREAD_NOTICE: &str = "Não foi possível ler o arquivo desta mensagem.";

// Returns the file the user asked to open or save and the stored path and name of the one to delete.
fn render_message(
    ui: &mut egui::Ui,
    message: &GmailMessage,
    removable: bool,
    save_enabled: bool,
) -> (Option<PathBuf>, Option<PathBuf>, Option<(String, String)>) {
    let (mut open, mut save, mut remove) = (None, None, None);
    egui::ScrollArea::vertical()
        .id_salt(("gmail-message", message.id))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let subject = or_else(&message.subject, "(sem assunto)");
            let title = ui.heading(subject);
            title.widget_info(|| WidgetInfo::labeled(Role::Heading, true, subject));
            for (name, value) in [
                ("De", &message.sender),
                ("Para", &message.recipients),
                ("Cc", &message.cc),
                ("Data", &message.date),
            ] {
                if !value.is_empty() {
                    ui.label(format!("{name}: {value}"));
                }
            }
            match &message.file {
                Some(file) => {
                    if item_view::can_open_generic_file(file)
                        && item_view::open_default_button(ui, "arquivo do e-mail", save_enabled)
                    {
                        open = Some(file.clone());
                    }
                    if item_view::save_button(ui, "arquivo do e-mail", save_enabled) {
                        save = Some(file.clone());
                    }
                }
                None => {
                    ui.label("Arquivo .eml ausente no disco.");
                }
            }
            if let Some(stored) = &message.path
                && item_view::delete_button(ui, "arquivo do e-mail", removable)
            {
                let target = email_name(&message.subject, &message.sender, &message.date);
                remove = Some((stored.clone(), target));
            }
            if !message.attachments.is_empty() {
                ui.add_space(12.0);
                heading(ui, "Anexos");
                for (index, attachment) in message.attachments.iter().enumerate() {
                    ui.push_id(index, |ui| {
                        ui.label(format!(
                            "{} · {} · {} bytes",
                            or_else(&attachment.name, "(sem nome)"),
                            or_else(&attachment.mime_type, "tipo desconhecido"),
                            attachment.size_bytes
                        ));
                        match &attachment.file {
                            Some(file) => {
                                if item_view::can_open_generic_file(file)
                                    && item_view::open_default_button(
                                        ui,
                                        &attachment.name,
                                        save_enabled,
                                    )
                                {
                                    open = Some(file.clone());
                                }
                                if item_view::save_button(ui, &attachment.name, save_enabled) {
                                    save = Some(file.clone());
                                }
                            }
                            None => {
                                ui.label("Anexo ausente no disco.");
                            }
                        }
                    });
                }
            }
            ui.add_space(12.0);
            if let Some(gap) = message.gap {
                ui.label(match gap {
                    gmail::BodyGap::Cut => CUT_NOTICE,
                    gmail::BodyGap::Unread => UNREAD_NOTICE,
                });
            }
            match &message.body {
                Some(body) => {
                    if ui.button("Copiar texto").clicked() {
                        ui.ctx().copy_text(body.clone());
                    }
                    if message.body_cut {
                        ui.label("Texto cortado por ser longo demais; o completo está no arquivo.");
                    }
                    ui.label(body);
                }
                None => {
                    if message.gap.is_none() {
                        ui.label("Não há texto legível nesta mensagem.");
                    }
                }
            }
        });
    (open, save, remove)
}

#[cfg(test)]
pub(super) mod tests {
    use crate::photos::{PhotoData, PhotoItem, PhotoQuery, Preview};
    use crate::timeline::TimelineCopy;
    use eframe::egui::accesskit::Role;
    use egui_kittest::{
        Harness,
        kittest::{NodeT as _, Queryable as _},
    };

    use std::sync::Mutex;

    use super::*;

    #[test]
    fn loaded_dashboard_exposes_real_summary_labels_and_file_names() {
        let mut app = DesktopApp::default();
        app.dashboard = DashboardState::Loaded(DashboardData {
            stats: crate::dashboard::DashboardStats {
                emails: 3,
                attachments: 2,
                photos: 4,
                videos: 1,
                storage_bytes: 1_073_741_824,
                missing_files: 1,
            },
            recent_files: vec![crate::dashboard::DashboardFile {
                name: "synthetic-report.txt".to_owned(),
                stored_path: "C:/synthetic-vault/vault/manual/synthetic-report.txt".to_owned(),
                file: PathBuf::from("C:/synthetic-vault/vault/manual/synthetic-report.txt"),
                source: "Arquivo".to_owned(),
                media_type: "file".to_owned(),
                size_bytes: 1_572_864,
                exists: true,
            }],
        });
        let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        harness.get_by_role_and_label(Role::Heading, "Indicadores do cofre");
        harness.get_by_role_and_label(Role::Label, "E-mails no disco");
        harness.get_by_role_and_label(Role::Label, "Anexos");
        harness.get_by_role_and_label(Role::Label, "Fotos");
        harness.get_by_role_and_label(Role::Label, "Vídeos");
        harness.get_by_role_and_label(Role::Label, "Armazenado");
        harness.get_by_role_and_label(Role::Label, "Arquivos ausentes");
        harness.get_by_role_and_label(Role::Heading, "Arquivos recentes");
        harness.get_by_role_and_label(Role::Label, "synthetic-report.txt");
        harness.get_by_role_and_label(Role::Label, "1.00 GiB");
        harness.get_by_role_and_label(Role::Label, "1.50 MiB");
        assert!(
            harness
                .query_by_label("Resumo local do cofre e das atividades recentes.")
                .is_none()
        );
    }

    #[test]
    fn loading_dashboard_exposes_an_accessible_status_message() {
        let mut app = DesktopApp::default();
        app.dashboard = DashboardState::Loading;
        app.dashboard_root = Some(PathBuf::from("C:/synthetic-vault"));
        let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        harness.get_by_role_and_label(Role::Status, "Carregando dados do cofre…");
    }

    #[test]
    fn loading_dashboard_disables_actions_that_start_another_read() {
        let mut app = DesktopApp::default();
        app.dashboard = DashboardState::Loading;
        app.dashboard_root = Some(PathBuf::from("C:/synthetic-vault"));
        let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Atualizar")
                .accesskit_node()
                .is_disabled()
        );
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Abrir outro cofre")
                .accesskit_node()
                .is_disabled()
        );
    }

    #[test]
    fn dashboard_is_published_while_the_health_read_is_still_running() {
        let (release, held) = mpsc::channel::<()>();
        let mut app = DesktopApp::default();
        app.load_root_with(
            PathBuf::from("C:/synthetic-missing-vault"),
            read_dashboard,
            move |_| {
                let _ = held.recv();
                Ok(synthetic_health())
            },
        );
        let mut harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        step_until(&mut harness, |app| {
            !matches!(app.dashboard, DashboardState::Loading)
        });
        assert!(
            !harness
                .get_by_role_and_label(Role::Button, "Atualizar")
                .accesskit_node()
                .is_disabled()
        );

        harness.state_mut().screen = Screen::Health;
        harness.step();
        harness.get_by_role_and_label(Role::Status, "Carregando dados do cofre…");
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Atualizar")
                .accesskit_node()
                .is_disabled()
        );

        release.send(()).expect("release the health read");
        step_until(&mut harness, |app| app.health.is_some());
        harness.step();
        harness.get_by_role_and_label(Role::Heading, "Atenção necessária");
    }

    #[test]
    fn refreshing_never_overlaps_health_reads_and_publishes_only_the_latest() {
        let (release, held) = mpsc::channel::<()>();
        let (started, starts) = mpsc::channel::<u64>();
        let health_read = |request: u64, held: Option<mpsc::Receiver<()>>| {
            let started = started.clone();
            move |_: &Path| {
                let _ = started.send(request);
                if let Some(held) = held {
                    let _ = held.recv();
                }
                Ok(HealthData {
                    indexed_files: request,
                    ..synthetic_health()
                })
            }
        };
        let root = PathBuf::from("C:/synthetic-missing-vault");
        let mut app = DesktopApp::default();
        app.load_root_with(root.clone(), read_dashboard, health_read(1, Some(held)));
        assert_eq!(starts.recv_timeout(Duration::from_secs(5)), Ok(1));
        app.load_root_with(root.clone(), read_dashboard, health_read(2, None));
        app.load_root_with(root, read_dashboard, health_read(3, None));
        assert!(
            starts.recv_timeout(Duration::from_millis(200)).is_err(),
            "a second health read started while the first was running"
        );

        let mut harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);
        release.send(()).expect("release the first health read");
        step_until(&mut harness, |app| app.health.is_some());

        let published = harness
            .state()
            .health
            .as_ref()
            .map(|data| data.indexed_files);
        assert_eq!(published, Some(3));
        assert_eq!(starts.try_iter().collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn refreshing_from_health_never_overlaps_dashboard_reads() {
        let (release, held) = mpsc::channel::<()>();
        let (started, starts) = mpsc::channel::<u64>();
        let dashboard_read = |request: u64, held: Option<mpsc::Receiver<()>>| {
            let started = started.clone();
            move |_: &Path| {
                let _ = started.send(request);
                if let Some(held) = held {
                    let _ = held.recv();
                }
                Ok(DashboardData {
                    stats: crate::dashboard::DashboardStats {
                        emails: request,
                        ..Default::default()
                    },
                    ..DashboardData::default()
                })
            }
        };
        let root = PathBuf::from("C:/synthetic-missing-vault");
        let mut app = DesktopApp::default();
        app.load_root_with(
            root.clone(),
            dashboard_read(1, Some(held)),
            crate::health::read_health,
        );
        assert_eq!(starts.recv_timeout(Duration::from_secs(5)), Ok(1));
        app.load_root_with(root, dashboard_read(2, None), crate::health::read_health);
        assert!(
            starts.recv_timeout(Duration::from_millis(200)).is_err(),
            "a second Dashboard read started while the first was running"
        );

        let mut harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);
        release.send(()).expect("release the first Dashboard read");
        step_until(&mut harness, |app| {
            !matches!(app.dashboard, DashboardState::Loading)
        });

        assert!(matches!(
            &harness.state().dashboard,
            DashboardState::Loaded(data) if data.stats.emails == 2
        ));
    }

    // Background reads finish on their own time; the spinner keeps `run` from settling.
    fn step_until(harness: &mut Harness<'_, DesktopApp>, done: impl Fn(&DesktopApp) -> bool) {
        for _ in 0..500 {
            harness.step();
            if done(harness.state()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the background read was not published");
    }

    #[test]
    fn keyboard_focus_walks_and_scrolls_the_whole_recent_list() {
        let mut app = DesktopApp::default();
        app.dashboard = DashboardState::Loaded(DashboardData {
            recent_files: (0..25)
                .map(|index| crate::dashboard::DashboardFile {
                    name: format!("synthetic-{index:02}.jpg"),
                    stored_path: format!(
                        "C:/synthetic-vault/vault/photos/synthetic-{index:02}.jpg"
                    ),
                    file: PathBuf::from(format!(
                        "C:/synthetic-vault/vault/photos/synthetic-{index:02}.jpg"
                    )),
                    source: "Fotos".to_owned(),
                    media_type: "photo".to_owned(),
                    size_bytes: 4096,
                    exists: true,
                })
                .collect(),
            ..DashboardData::default()
        });
        let mut harness = Harness::builder()
            .with_size(egui::vec2(900.0, 620.0))
            .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        // Twelve navigation buttons, the resilience disclosure, and the two header actions precede
        // the 25 rows.
        for _ in 0..40 {
            harness.key_press(egui::Key::Tab);
            harness.run();
        }

        let last = harness.get_by_role_and_label(Role::Label, "synthetic-24.jpg");
        assert!(last.is_focused(), "the last row should be reachable by Tab");
        assert!(
            last.rect().bottom() <= 620.0,
            "the focused row should be scrolled into view: {:?}",
            last.rect()
        );
    }

    #[test]
    fn open_action_is_left_for_the_window_shell_to_parent() {
        let mut harness =
            Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), DesktopApp::default());

        harness
            .get_by_role_and_label(Role::Button, "Abrir cofre")
            .click();
        harness.run();

        assert!(harness.state().open_requested);
    }

    #[test]
    fn loaded_dashboard_has_a_1280_pixel_render() {
        let mut app = DesktopApp::default();
        app.dashboard = DashboardState::Loaded(DashboardData {
            stats: crate::dashboard::DashboardStats {
                emails: 3,
                attachments: 2,
                photos: 4,
                videos: 1,
                storage_bytes: 1_073_741_824,
                missing_files: 1,
            },
            recent_files: (0..8)
                .map(|index| crate::dashboard::DashboardFile {
                    name: format!("synthetic-photo-archive-item-{index:02}.jpg"),
                    stored_path: format!(
                        "C:/synthetic-vault/vault/photos/synthetic-photo-archive-item-{index:02}.jpg"
                    ),
                    file: PathBuf::from(format!(
                        "C:/synthetic-vault/vault/photos/synthetic-photo-archive-item-{index:02}.jpg"
                    )),
                    source: "Fotos".to_owned(),
                    media_type: "photo".to_owned(),
                    size_bytes: 4096,
                    exists: true,
                })
                .collect(),
        });
        let mut harness = Harness::builder()
            .with_size(egui::vec2(1280.0, 800.0))
            .with_theme(egui::Theme::Dark)
            .build_ui_state(
                |ui, app: &mut DesktopApp| {
                    egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                },
                app,
            );
        harness.run();

        let image = harness.render().expect("render the loaded dashboard");
        assert_eq!(image.dimensions(), (1280, 800));

        if let Some(path) = evidence_path("dashboard-dark-1280x800.png") {
            image.save(path).expect("save desktop screenshot evidence");
        }
    }

    #[test]
    fn dashboard_resilience_has_a_1280_pixel_render() {
        for (theme, shade) in [(egui::Theme::Dark, "dark"), (egui::Theme::Light, "light")] {
            for (width, height) in [(1280, 800), (900, 620)] {
                let mut app = DesktopApp::default();
                app.dashboard_root = Some(PathBuf::from("C:/synthetic-vault"));
                app.dashboard = DashboardState::Loaded(DashboardData::default());
                app.resilience.data = Some(resilience_view::fixture());
                let mut harness = Harness::builder()
                    .with_size(egui::vec2(width as f32, height as f32))
                    .with_theme(theme)
                    .build_ui_state(
                        |ui, app: &mut DesktopApp| {
                            egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                        },
                        app,
                    );
                harness.run();
                assert!(harness.query_by_label("Cofre local").is_none());
                assert!(harness.query_by_label("ÁREAS").is_none());
                harness
                    .get_by_label("Resiliência indicativa · 33/100")
                    .click();
                harness.step();

                for label in [
                    "archive",
                    "Backup: desconhecido",
                    "29/12/2026 12:00 UTC",
                    "29/12/2026 13:00 UTC",
                ] {
                    let shown = harness.get_by_label(label).rect();
                    assert!(
                        shown.height() < 24.0,
                        "{label} wraps in the resilience table at {width}x{height}: {shown:?}"
                    );
                    assert!(
                        shown.right() <= width as f32,
                        "{label} extends past the resilience table viewport at {width}x{height}: {shown:?}"
                    );
                }
                let first_row_last = harness.get_by_label("29/12/2026 13:00 UTC").rect();
                let second_row_first = harness.get_by_label("archive").rect();
                assert!(
                    first_row_last.bottom() <= second_row_first.top(),
                    "resilience rows overlap at {width}x{height}: {first_row_last:?} and {second_row_first:?}"
                );

                let image = harness
                    .render()
                    .expect("render the dashboard resilience score");
                assert_eq!(image.dimensions(), (width as u32, height as u32));
                if let Some(path) = evidence_path(&format!(
                    "dashboard-resilience-{shade}-{width}x{height}.png"
                )) {
                    image
                        .save(path)
                        .expect("save dashboard resilience screenshot evidence");
                }
            }
        }
    }

    #[test]
    fn dashboard_recovery_center_has_a_1280_pixel_render() {
        for (theme, shade) in [(egui::Theme::Dark, "dark"), (egui::Theme::Light, "light")] {
            for (width, height) in [(1280, 800), (900, 620)] {
                let mut app = DesktopApp::default();
                app.dashboard_root = Some(PathBuf::from("C:/synthetic-vault"));
                app.dashboard = DashboardState::Loaded(DashboardData::default());
                app.resilience.data = Some(resilience_view::fixture());
                let mut harness = Harness::builder()
                    .with_size(egui::vec2(width as f32, height as f32))
                    .with_theme(theme)
                    .build_ui_state(
                        |ui, app: &mut DesktopApp| {
                            egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                        },
                        app,
                    );
                harness.run();
                harness
                    .get_by_label("Centro de recuperação · Requer atenção")
                    .click();
                harness.step();

                if width == 900 {
                    for label in ["Arquivos recentes", "Nenhum arquivo indexado no cofre."] {
                        let shown = harness.get_by_label(label).rect();
                        assert!(
                            shown.top() >= 0.0 && shown.bottom() <= height as f32,
                            "{label} is outside the viewport at {width}x{height}: {shown:?}"
                        );
                        assert!(
                            shown.right() <= width as f32,
                            "{label} extends past the viewport at {width}x{height}: {shown:?}"
                        );
                    }
                    let single_line = harness.get_by_label("Réplica: falhou").rect().height();
                    for label in [
                        "Backup diário: atual · 29/12/2026 12:00 UTC",
                        "Verificação integral: nunca feita",
                        "Réplica: falhou",
                        "Teste de restauração: falhou · 29/12/2026 13:00 UTC",
                    ] {
                        let shown = harness.get_by_label(label).rect();
                        assert!(
                            shown.right() <= width as f32,
                            "{label} extends past the viewport at {width}x{height}: {shown:?}"
                        );
                        assert!(
                            shown.height() <= single_line + 0.5,
                            "{label} wraps past one line at {width}x{height}: {shown:?}"
                        );
                    }
                }

                if width == 1280 {
                    for label in [
                        "Espaço livre: 10.0 GB · mínimo: 20.0 GB",
                        "Frescor por origem",
                        "Teste sintético: concluído em 29/12/2026 12:10 UTC · não é evidência de restauração real.",
                    ] {
                        let shown = harness.get_by_label(label).rect();
                        assert!(
                            shown.bottom() <= height as f32,
                            "{label} is below the recovery center viewport at {width}x{height}: {shown:?}"
                        );
                        assert!(
                            shown.right() <= width as f32,
                            "{label} extends past the recovery center viewport at {width}x{height}: {shown:?}"
                        );
                    }
                }

                let image = harness
                    .render()
                    .expect("render the dashboard recovery center");
                assert_eq!(image.dimensions(), (width as u32, height as u32));
                if let Some(path) =
                    evidence_path(&format!("dashboard-recovery-{shade}-{width}x{height}.png"))
                {
                    image
                        .save(path)
                        .expect("save dashboard recovery screenshot evidence");
                }

                if width == 900 && shade == "dark" {
                    let last = "Teste sintético: concluído em 29/12/2026 12:10 UTC · não é evidência de restauração real.";
                    harness
                        .get_by_label("Centro de recuperação · Requer atenção")
                        .focus();
                    harness.step();
                    for _ in 0..30 {
                        if harness
                            .query_by_label(last)
                            .is_some_and(|label| label.is_focused())
                        {
                            break;
                        }
                        harness.key_press(egui::Key::Tab);
                        harness.run();
                    }
                    let label = harness.get_by_label(last);
                    assert!(
                        label.is_focused(),
                        "the last recovery item should be reachable by Tab"
                    );
                    assert!(
                        label.rect().top() >= 0.0,
                        "the focused recovery item should be scrolled into view: {:?}",
                        label.rect()
                    );
                    assert!(
                        label.rect().bottom() <= height as f32,
                        "the focused recovery item should be scrolled into view: {:?}",
                        label.rect()
                    );
                    assert!(
                        label.rect().right() <= width as f32,
                        "the focused recovery item should not overflow: {:?}",
                        label.rect()
                    );
                }
            }
        }
    }

    #[test]
    fn dashboard_recovery_center_leaves_recent_files_visible_at_900x620() {
        let mut app = DesktopApp::default();
        app.dashboard_root = Some(PathBuf::from("C:/synthetic-vault"));
        app.dashboard = DashboardState::Loaded(DashboardData {
            recent_files: vec![crate::dashboard::DashboardFile {
                name: "synthetic-report.txt".to_owned(),
                stored_path: "C:/synthetic-vault/vault/manual/synthetic-report.txt".to_owned(),
                file: PathBuf::from("C:/synthetic-vault/vault/manual/synthetic-report.txt"),
                source: "Arquivo".to_owned(),
                media_type: "file".to_owned(),
                size_bytes: 1_572_864,
                exists: true,
            }],
            ..DashboardData::default()
        });
        app.resilience.data = Some(resilience_view::fixture());
        let mut harness = Harness::builder()
            .with_size(egui::vec2(900.0, 620.0))
            .build_ui_state(
                |ui, app: &mut DesktopApp| {
                    egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                },
                app,
            );
        harness.run();
        harness
            .get_by_label("Centro de recuperação · Requer atenção")
            .click();
        harness.step();

        let row = harness.get_by_label("synthetic-report.txt");
        assert!(
            row.rect().top() >= 0.0 && row.rect().bottom() <= 620.0,
            "the first recent file should remain inside the viewport: {:?}",
            row.rect()
        );
        assert!(
            row.rect().right() <= 900.0,
            "the first recent file should not overflow: {:?}",
            row.rect()
        );
    }

    fn synthetic_health() -> HealthData {
        HealthData {
            free_bytes: Some(120 * 1_073_741_824),
            minimum_free_gb: Some(20.0),
            indexed_files: 10,
            indexed_bytes: 1_073_741_824,
            missing_files: 1,
            daily_backup: crate::health::Evidence::Current,
            full_verification: crate::health::Evidence::Stale,
            temp_files: Some(0),
            runs: vec![crate::health::Run {
                label: "Última execução",
                source: "localvault".to_owned(),
                mode: "daily_backup".to_owned(),
                status: "ok".to_owned(),
                started_at: "2026-01-02T03:04:05+00:00".to_owned(),
            }],
            sources: vec![crate::health::SourceTotal {
                source: "google_photos_takeout".to_owned(),
                files: 4,
                bytes: 2_097_152,
            }],
            protection: crate::protection::Protection {
                drill: crate::protection::Drill::Current,
                replica: Replica::Recorded {
                    destination: r"E:\Replica".to_owned(),
                    situation: "Concluída",
                    date: Some("2026-01-02".to_owned()),
                    current: true,
                },
                scheduler: crate::protection::Scheduler::Registered(
                    "LocalVault Daily Backup".to_owned(),
                ),
            },
            ..HealthData::default()
        }
    }

    fn health_app() -> DesktopApp {
        DesktopApp {
            screen: Screen::Health,
            health: Some(synthetic_health()),
            ..DesktopApp::default()
        }
    }

    #[test]
    fn health_screen_exposes_checks_and_never_claims_full_health() {
        let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), health_app());

        harness.get_by_role_and_label(Role::Heading, "Atenção necessária");
        harness.get_by_role_and_label(Role::Label, "2 verificação(ões) pedem atenção.");
        // The focusable name carries the result, not only the check's title.
        harness.get_by_role_and_label(
            Role::Label,
            "Espaço livre: OK. 120.0 GiB livres; mínimo configurado 20.0 GiB",
        );
        harness.get_by_role_and_label(
            Role::Label,
            "Verificação completa: Atenção. A última evidência tem mais de 30 dias",
        );
        harness.get_by_role_and_label(Role::Heading, "Ainda não avaliado nesta versão");
    }

    #[test]
    fn health_screen_says_where_the_indexed_files_came_from() {
        let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), health_app());

        harness.get_by_role_and_label(Role::Heading, "Origem dos arquivos indexados");
        harness.get_by_role_and_label(
            Role::Label,
            "google_photos_takeout: 4 arquivo(s) · 2.00 MiB",
        );
    }

    #[test]
    fn health_screen_names_every_kind_of_run_it_counts_as_stuck() {
        let mut app = health_app();
        app.health.as_mut().expect("synthetic health").stale_runs = 2;
        let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        harness.get_by_role_and_label(
            Role::Label,
            "Execuções interrompidas ou em andamento antigas (12 h+ ou sem horário legível): 2",
        );
    }

    #[test]
    fn keyboard_focus_scrolls_the_health_list_to_the_last_run() {
        let mut harness = Harness::builder()
            .with_size(egui::vec2(900.0, 620.0))
            .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), health_app());

        // Twelve navigation buttons, two header actions, nine checks, four indicators and one run.
        for _ in 0..28 {
            harness.key_press(egui::Key::Tab);
            harness.run();
        }

        let last = harness.get_by_role_and_label(
            Role::Label,
            "Última execução: localvault · daily_backup, ok, 2026-01-02T03:04:05+00:00",
        );
        assert!(last.is_focused(), "the run row should be reachable by Tab");
        assert!(
            last.rect().bottom() <= 620.0,
            "the focused row should be scrolled into view: {:?}",
            last.rect()
        );
    }

    #[test]
    fn keyboard_focus_reaches_what_the_health_screen_has_not_evaluated() {
        let mut harness = Harness::builder()
            .with_size(egui::vec2(900.0, 620.0))
            .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), health_app());

        // Past the last run, which the test above reaches, the one indexed origin and the replica.
        for _ in 0..31 {
            harness.key_press(egui::Key::Tab);
            harness.run();
        }

        let note = harness.get_by_role_and_label(
            Role::Label,
            "Conferência dos arquivos da réplica e clone de dados.",
        );
        assert!(note.is_focused(), "the note should be reachable by Tab");
        assert!(
            note.rect().bottom() <= 620.0,
            "the focused note should be scrolled into view: {:?}",
            note.rect()
        );
    }

    #[test]
    fn health_screen_speaks_drill_task_and_replica_without_claiming_a_checked_copy() {
        let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), health_app());

        harness.get_by_role_and_label(
            Role::Label,
            "Ensaio de restauração: OK. Ensaio com o cofre aprovado nos últimos 90 dias",
        );
        harness.get_by_role_and_label(
            Role::Label,
            "Agendador do Windows: OK. “LocalVault Daily Backup” registrada no Windows",
        );
        harness.get_by_role_and_label(
            Role::Label,
            "Situação da réplica: E:\\Replica. Registrada como: Concluída, em 2026-01-02 (UTC ou fuso registrado).",
        );
    }

    #[test]
    fn the_task_list_is_asked_only_when_health_is_opened_or_refreshed() {
        static QUERIES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        fn counted() -> Option<String> {
            QUERIES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(String::new())
        }
        let queries = || QUERIES.load(std::sync::atomic::Ordering::SeqCst);
        let settled = |app: &DesktopApp| {
            app.health.is_some()
                && !app.health_read.pending()
                && matches!(&app.dashboard, DashboardState::Loaded(_))
        };

        let (mut app, _, _) = vault_app(Screen::Dashboard, "task-queries");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let index = synthetic_index(&root);
        app.query_tasks = counted;
        app.load_root(root.clone());
        let mut harness = harness_for(app);
        step_until(&mut harness, settled);
        assert_eq!(queries(), 1);

        index
            .execute_batch(
                "INSERT INTO backup_runs VALUES
                     (1, 'photos', 'takeout', 'ok', '2026-01-03', '2026-01-03', 1, 0, 0, 9, NULL);",
            )
            .expect("record an external run");
        follow_until(&mut harness, |app| {
            app.health
                .as_ref()
                .is_some_and(|health| !health.runs.is_empty())
        });
        assert_eq!(queries(), 1, "a change in the vault must not ask again");

        press(&mut harness, "Saúde");
        step_until(&mut harness, settled);
        assert_eq!(queries(), 2);

        press(&mut harness, "Atualizar");
        step_until(&mut harness, settled);
        assert_eq!(queries(), 3);
        drop(index);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_task_list_that_failed_is_asked_again() {
        static QUERIES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        fn failing_once() -> Option<String> {
            (QUERIES.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0).then(String::new)
        }

        let (mut app, _, _) = vault_app(Screen::Health, "task-retry");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let index = synthetic_index(&root);
        app.query_tasks = failing_once;
        app.load_root(root.clone());
        let mut harness = harness_for(app);

        follow_until(&mut harness, |app| {
            app.health.as_ref().is_some_and(|health| {
                health.protection.scheduler != crate::protection::Scheduler::Failed
            })
        });

        assert_eq!(QUERIES.load(std::sync::atomic::Ordering::SeqCst), 2);
        drop(index);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn opening_health_gives_a_partial_read_its_tries_again() {
        let (mut app, _, _) = vault_app(Screen::Dashboard, "retries-reset");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let index = synthetic_index(&root);
        app.query_tasks = || None;
        app.load_root(root.clone());
        let mut harness = harness_for(app);
        step_until(&mut harness, |app| {
            app.health.is_some() && !app.health_read.pending()
        });
        harness.state_mut().health_retries = PARTIAL_RETRIES;

        press(&mut harness, "Saúde");
        step_until(&mut harness, |app| !app.health_read.pending());

        assert!(harness.state().health_retries < PARTIAL_RETRIES);
        drop(index);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn opening_health_reads_it_again() {
        let (mut app, _, _) = vault_app(Screen::Dashboard, "health-reopen");
        let root = app.dashboard_root.clone().expect("synthetic root");
        app.health = Some(synthetic_health());
        let mut harness = harness_for(app);
        assert!(!harness.state().health_read.pending());

        press(&mut harness, "Saúde");

        // The read started, or has already answered for a folder that has no index.
        assert!(
            harness.state().health_read.pending() || harness.state().health_failed,
            "opening Saúde should read it again"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn health_protection_has_a_1280_pixel_render_and_one_at_the_minimum_window() {
        for (width, height) in [(1280.0, 800.0), (900.0, 620.0)] {
            let mut harness = Harness::builder()
                .with_size(egui::vec2(width, height))
                .with_theme(egui::Theme::Dark)
                .build_ui_state(
                    |ui, app: &mut DesktopApp| {
                        egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                    },
                    health_app(),
                );
            // To the end of the list, where the replica and what is not evaluated are.
            for _ in 0..27 {
                harness.key_press(egui::Key::Tab);
                harness.run();
            }

            let image = harness.render().expect("render the protection rows");
            assert_eq!(image.dimensions(), (width as u32, height as u32));
            let name = format!("health-protection-dark-{width}x{height}.png");
            if let Some(path) = evidence_path(&name) {
                image.save(path).expect("save desktop screenshot evidence");
            }
        }
    }

    #[test]
    fn health_screen_has_a_1280_pixel_render() {
        let mut harness = Harness::builder()
            .with_size(egui::vec2(1280.0, 800.0))
            .with_theme(egui::Theme::Dark)
            .build_ui_state(
                |ui, app: &mut DesktopApp| {
                    egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                },
                health_app(),
            );
        harness.run();

        let image = harness.render().expect("render the health screen");
        assert_eq!(image.dimensions(), (1280, 800));
        if let Some(path) = evidence_path("health-dark-1280x800.png") {
            image.save(path).expect("save desktop screenshot evidence");
        }
    }

    fn synthetic_timeline() -> TimelineData {
        let event =
            |title: &str, media_type: &str, summary: &str, detail: TimelineDetail| TimelineItem {
                source: if media_type == "email" {
                    "gmail"
                } else {
                    "photos"
                }
                .to_owned(),
                identity: title.to_owned(),
                media_type: media_type.to_owned(),
                title: title.to_owned(),
                summary: summary.to_owned(),
                timestamp: None,
                detail: Some(detail),
                copies: Vec::new(),
            };
        let dated = |value: &str, field, source, confidence| {
            crate::timeline::evidence(value.to_owned(), field, source, confidence)
                .expect("synthetic timestamp should parse")
        };
        TimelineData {
            items: vec![
                TimelineItem {
                    timestamp: Some(dated(
                        "2026-01-02",
                        "google_metadata_date",
                        "google_metadata",
                        Confidence::High,
                    )),
                    copies: vec![TimelineCopy {
                        title: "synthetic-copy.jpg".to_owned(),
                        detail: Some(TimelineDetail::Photo(2)),
                    }],
                    ..event("synthetic-photo.jpg", "photo", "", TimelineDetail::Photo(1))
                },
                TimelineItem {
                    timestamp: Some(dated(
                        "2026-01-03T10:15:00-03:00",
                        "message_date",
                        "email_date_header",
                        Confidence::Medium,
                    )),
                    ..event(
                        "Mensagem sintética",
                        "email",
                        "Remetente <remetente@example.invalid>",
                        TimelineDetail::Gmail(7),
                    )
                },
                event(
                    "synthetic-undated.mp4",
                    "video",
                    "",
                    TimelineDetail::Photo(3),
                ),
            ],
            total: 22,
            page: 1,
            sources: vec!["gmail".to_owned(), "photos".to_owned()],
            media_types: vec!["email".to_owned(), "photo".to_owned()],
            location_available: true,
        }
    }

    fn timeline_app() -> DesktopApp {
        DesktopApp {
            screen: Screen::Timeline,
            dashboard_root: Some(PathBuf::from("C:/synthetic-missing-vault")),
            timeline: Some(synthetic_timeline()),
            ..DesktopApp::default()
        }
    }

    fn repeated_timeline(prefix: &str) -> TimelineData {
        TimelineData {
            items: (0..PAGE_SIZE)
                .map(|index| {
                    let title = format!("{prefix}-{index:02}");
                    TimelineItem {
                        source: "photos".to_owned(),
                        identity: title.clone(),
                        media_type: "video".to_owned(),
                        title,
                        detail: Some(TimelineDetail::Photo(index as i64 + 1)),
                        ..TimelineItem::default()
                    }
                })
                .collect(),
            total: PAGE_SIZE,
            page: 1,
            ..TimelineData::default()
        }
    }

    #[test]
    fn timeline_screen_exposes_named_filters_events_and_copies() {
        let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), timeline_app());

        for label in [
            "Data inicial",
            "Data final",
            "Pessoa ou e-mail exato",
            "Localização",
        ] {
            harness.get_by_role_and_label(Role::TextInput, label);
        }
        for day in ["2026-01-02", "2026-01-03 UTC", "Data não identificada"] {
            harness.get_by_role_and_label(Role::Heading, day);
        }
        harness.get_by_role_and_label(
            Role::Label,
            "synthetic-photo.jpg. Foto · 2026-01-02.",
        );
        harness.get_by_role_and_label(
            Role::Label,
            "synthetic-undated.mp4. Vídeo · Data não identificada.",
        );
        harness.get_by_role_and_label(
            Role::Label,
            "Mensagem sintética. E-mail · 2026-01-03T10:15:00-03:00. \
             Remetente <remetente@example.invalid>.",
        );
        harness.get_by_role_and_label(Role::Button, "Abrir foto: synthetic-photo.jpg");
        harness.get_by_role_and_label(Role::Button, "Abrir e-mail: Mensagem sintética");
        harness.get_by_role_and_label(Role::Button, "Abrir vídeo: synthetic-undated.mp4");
        harness.get_by_label("Outras cópias arquivadas (1)");
        harness.get_by_role_and_label(Role::Label, "Itens 1-3 de 22");
    }

    #[test]
    fn timeline_events_show_only_name_kind_and_date_in_the_screen_and_accessible_name() {
        let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), timeline_app());

        let labels: Vec<_> = harness
            .get_all_by_role(Role::Label)
            .filter_map(|node| node.accesskit_node().label())
            .collect();
        for label in labels {
            for technical in [
                "Campo da data",
                "Origem:",
                "Confiança:",
                "Precisão:",
                "Sem data válida",
                "google_metadata_date",
                "email_date_header",
            ] {
                assert!(
                    !label.contains(technical),
                    "technical date evidence {technical:?} leaked into {label:?}"
                );
            }
        }
        assert!(
            harness
                .query_by_label(concat!(
                    "Campo da data: google_metadata_date · Origem: google_metadata · ",
                    "Confiança: alta · Precisão: data"
                ))
                .is_none()
        );
        assert!(harness.query_by_label("Sem data válida").is_none());
    }

    #[test]
    fn a_timeline_message_opens_its_row_and_returns_focus_with_the_filters() {
        let (release, held) = mpsc::channel::<()>();
        let mut app = timeline_app();
        app.timeline_query.person = "bob".to_owned();
        app.timeline_query.page = 2;
        app.timeline_draft.person = "bob".to_owned();
        app.timeline_draft.date_from = "2026-01-01".to_owned();
        app.message_read.start(move || {
            let _ = held.recv();
            Err(DashboardError::IndexUnreadable)
        });
        let mut harness = harness_for(app);
        harness.step();

        press(&mut harness, "Abrir e-mail: Mensagem sintética");
        assert_eq!(harness.state().screen, Screen::Gmail);
        assert_eq!(harness.state().opened, Some(7));
        assert_eq!(
            harness.state().message_origin,
            Some(TimelineDetail::Gmail(7))
        );
        harness.get_by_role_and_label(Role::Button, "Voltar para a linha do tempo");
        harness.state_mut().message_read.queued = Some(Box::new(|| Ok(synthetic_message())));
        release.send(()).expect("release the held message read");
        step_until(&mut harness, |app| app.message.is_some());
        harness.get_by_label("Olá, segue o orçamento.");

        press(&mut harness, "Voltar para a linha do tempo");
        assert_eq!(harness.state().screen, Screen::Timeline);
        assert!(harness.state().opened.is_none());
        assert!(harness.state().message.is_none());
        assert!(harness.state().message_origin.is_none());
        assert_eq!(harness.state().timeline_query.person, "bob");
        assert_eq!(harness.state().timeline_query.page, 2);
        assert_eq!(harness.state().timeline_draft.person, "bob");
        assert_eq!(harness.state().timeline_draft.date_from, "2026-01-01");
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Abrir e-mail: Mensagem sintética")
                .is_focused()
        );
    }

    #[test]
    fn a_timeline_photo_opens_its_detail_without_gallery_stepping() {
        let mut app = timeline_app();
        app.photos.data = photos_app().photos.data;
        app.timeline_query.source = "photos".to_owned();
        app.timeline_query.page = 2;
        let mut harness = harness_for(app);
        harness.step();

        press(&mut harness, "Abrir foto: synthetic-photo.jpg");
        assert_eq!(harness.state().screen, Screen::Photos);
        assert_eq!(harness.state().photos.opened, Some(1));
        assert_eq!(
            harness.state().photos.timeline_origin,
            Some(TimelineDetail::Photo(1))
        );
        harness.get_by_label("Câmera: Canon");
        harness.get_by_role_and_label(Role::Button, "Voltar para a linha do tempo");
        assert!(
            harness
                .query_by_role_and_label(Role::Button, "Anterior")
                .is_none()
        );
        assert!(
            harness
                .query_by_role_and_label(Role::Button, "Próxima")
                .is_none()
        );

        press(&mut harness, "Voltar para a linha do tempo");
        assert_eq!(harness.state().screen, Screen::Timeline);
        assert!(harness.state().photos.opened.is_none());
        assert!(harness.state().photos.timeline_origin.is_none());
        assert_eq!(harness.state().timeline_query.source, "photos");
        assert_eq!(harness.state().timeline_query.page, 2);
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Abrir foto: synthetic-photo.jpg")
                .is_focused()
        );
    }

    #[test]
    fn an_archived_photo_copy_opens_by_id_and_returns_focus_to_the_expanded_copy() {
        let (release, held) = mpsc::channel::<()>();
        let mut app = timeline_app();
        app.timeline_query.person = "bob".to_owned();
        app.timeline_query.page = 2;
        app.photos.detail_read.start(move || {
            let _ = held.recv();
            Err(DashboardError::IndexUnreadable)
        });
        let mut harness = harness_for(app);
        harness.step();

        harness.get_by_label("Outras cópias arquivadas (1)").click();
        harness.run();
        press(&mut harness, "Abrir cópia arquivada: synthetic-copy.jpg");
        assert_eq!(harness.state().screen, Screen::Photos);
        assert_eq!(harness.state().photos.opened, Some(2));
        assert_eq!(
            harness.state().photos.timeline_origin,
            Some(TimelineDetail::Photo(2))
        );
        assert_eq!(harness.state().photos.detail, None);

        harness.state_mut().photos.detail_read.queued =
            Some(Box::new(|| Ok(photo(2, "copiada.jpg", false, None))));
        release.send(()).expect("release the held photo read");
        step_until(&mut harness, |app| app.photos.detail.is_some());
        harness.get_by_label("Câmera: Canon");

        press(&mut harness, "Voltar para a linha do tempo");
        assert_eq!(harness.state().screen, Screen::Timeline);
        assert_eq!(harness.state().timeline_query.person, "bob");
        assert_eq!(harness.state().timeline_query.page, 2);
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Abrir cópia arquivada: synthetic-copy.jpg")
                .is_focused()
        );
    }

    #[test]
    fn returning_to_a_collapsed_copy_disclosure_opens_and_focuses_it() {
        let mut app = timeline_app();
        app.timeline_focus = Some(TimelineDetail::Photo(2));
        let mut harness = harness_for(app);
        harness.run();

        let copy = harness
            .get_by_role_and_label(Role::Button, "Abrir cópia arquivada: synthetic-copy.jpg");
        assert!(copy.is_focused());
        assert!(harness.state().timeline_focus.is_none());
        harness.get_by_label("Outras cópias arquivadas (1)");
    }

    #[test]
    fn returning_to_a_missing_timeline_event_focuses_the_filter_button() {
        let mut app = timeline_app();
        app.timeline_focus = Some(TimelineDetail::Photo(99));
        let mut harness = harness_for(app);
        harness.step();
        harness.step();

        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Filtrar")
                .is_focused()
        );
        assert!(harness.state().timeline_focus.is_none());
    }

    #[test]
    fn a_timeline_email_copy_opens_its_own_message_row() {
        let (release, held) = mpsc::channel::<()>();
        let mut app = timeline_app();
        app.timeline = Some(TimelineData {
            items: vec![TimelineItem {
                source: "gmail".to_owned(),
                identity: "principal".to_owned(),
                media_type: "email".to_owned(),
                title: "Mensagem principal".to_owned(),
                detail: Some(TimelineDetail::Gmail(7)),
                copies: vec![TimelineCopy {
                    title: "Mensagem arquivada".to_owned(),
                    detail: Some(TimelineDetail::Gmail(8)),
                }],
                ..TimelineItem::default()
            }],
            total: 1,
            page: 1,
            ..TimelineData::default()
        });
        app.message_read.start(move || {
            let _ = held.recv();
            Err(DashboardError::IndexUnreadable)
        });
        let mut harness = harness_for(app);
        harness.step();

        harness.get_by_label("Outras cópias arquivadas (1)").click();
        harness.run();
        press(&mut harness, "Abrir cópia arquivada: Mensagem arquivada");
        assert_eq!(harness.state().screen, Screen::Gmail);
        assert_eq!(harness.state().opened, Some(8));
        assert_eq!(
            harness.state().message_origin,
            Some(TimelineDetail::Gmail(8))
        );
        release.send(()).expect("release the held message read");
        step_until(&mut harness, |app| !app.message_read.pending());
    }

    #[test]
    fn timeline_identifies_utc_headings_and_source_date_filter_semantics() {
        let mut app = timeline_app();
        app.timeline = Some(TimelineData {
            items: vec![TimelineItem {
                source: "gmail".to_owned(),
                identity: "offset-mail".to_owned(),
                media_type: "email".to_owned(),
                title: "Offset mail".to_owned(),
                timestamp: Some(
                    crate::timeline::evidence(
                        "2026-01-01T22:00:00-03:00".to_owned(),
                        "message_date",
                        "email_date_header",
                        Confidence::Medium,
                    )
                    .expect("the offset date should parse"),
                ),
                ..TimelineItem::default()
            }],
            total: 1,
            page: 1,
            ..TimelineData::default()
        });
        let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        harness.get_by_role_and_label(Role::Heading, "2026-01-02 UTC");
        assert!(harness
            .query_by_label(
                "Grupos por dia; horários confirmados usam UTC; filtros usam o dia escrito na data original da origem."
            )
            .is_none());
    }

    #[test]
    fn timeline_groups_confirmed_instants_by_utc_day_and_keeps_day_precision() {
        let event = |title: &str, value: &str, order_key| TimelineItem {
            source: "gmail".to_owned(),
            identity: title.to_owned(),
            media_type: "email".to_owned(),
            title: title.to_owned(),
            timestamp: Some(crate::timeline::Timestamp {
                value: value.to_owned(),
                field: "message_date",
                source: "email_date_header",
                confidence: Confidence::Medium,
                has_time: true,
                order_key,
            }),
            ..TimelineItem::default()
        };
        let original_dates = [
            ("UTC first", "2026-01-01T23:30:00Z"),
            ("UTC second", "2026-01-02T00:15:00Z"),
            ("Offset third", "2026-01-01T22:00:00-03:00"),
        ];
        let mut app = timeline_app();
        app.timeline = Some(TimelineData {
            items: vec![
                event("UTC first", original_dates[0].1, 1_767_310_200_000_000),
                event("UTC second", original_dates[1].1, 1_767_312_900_000_000),
                event("Offset third", original_dates[2].1, 1_767_315_600_000_000),
                TimelineItem {
                    source: "photos".to_owned(),
                    identity: "unknown-zone".to_owned(),
                    media_type: "photo".to_owned(),
                    title: "Unknown zone".to_owned(),
                    timestamp: Some(crate::timeline::Timestamp {
                        value: "2026-01-03T23:30:00-00:00".to_owned(),
                        field: "exif_date",
                        source: "exif",
                        confidence: Confidence::Medium,
                        has_time: false,
                        order_key: 1_767_398_400_000_000,
                    }),
                    ..TimelineItem::default()
                },
                TimelineItem {
                    source: "gmail".to_owned(),
                    identity: "Undated".to_owned(),
                    media_type: "email".to_owned(),
                    title: "Undated".to_owned(),
                    ..TimelineItem::default()
                },
            ],
            total: 5,
            page: 1,
            ..TimelineData::default()
        });
        let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        let day_headings: Vec<_> = harness
            .get_all_by_role(Role::Heading)
            .filter_map(|heading| heading.accesskit_node().label())
            .filter(|label| label.starts_with("2026-"))
            .collect();
        assert_eq!(
            day_headings,
            ["2026-01-01 UTC", "2026-01-02 UTC", "2026-01-03"]
        );
        harness.get_by_role_and_label(Role::Heading, "Data não identificada");
        for (title, value) in original_dates {
            let spoken = format!("{title}. E-mail · {value}.");
            harness.get_by_role_and_label(Role::Label, &spoken);
        }
        harness.get_by_role_and_label(Role::Label, "Unknown zone. Foto · 2026-01-03.");
    }

    #[test]
    fn timeline_filters_apply_only_when_asked_and_restart_at_the_first_page() {
        let mut app = timeline_app();
        app.timeline_query.page = 2;
        app.timeline_draft.person = "bob".to_owned();
        let mut harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);
        assert_eq!(harness.state().timeline_query.person, "");

        harness
            .get_by_role_and_label(Role::Button, "Filtrar")
            .click();
        // Not `run`: the read the click starts shows a spinner, which never settles.
        harness.run_steps(3);

        let applied = &harness.state().timeline_query;
        assert_eq!((applied.person.as_str(), applied.page), ("bob", 0));
    }

    #[test]
    fn timeline_paging_keeps_the_applied_filters_not_the_draft() {
        let mut app = timeline_app();
        app.timeline_query.source = "photos".to_owned();
        app.timeline_draft.person = "not applied".to_owned();
        let mut harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        harness
            .get_by_role_and_label(Role::Button, "Próxima página")
            .click();
        // Not `run`: the read the click starts shows a spinner, which never settles.
        harness.run_steps(3);

        let applied = &harness.state().timeline_query;
        assert_eq!(
            (
                applied.source.as_str(),
                applied.person.as_str(),
                applied.page
            ),
            ("photos", "", 2)
        );
    }

    #[test]
    fn timeline_paging_keeps_keyboard_focus_while_the_page_is_read() {
        let mut harness =
            Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), timeline_app());
        harness
            .get_by_role_and_label(Role::Button, "Próxima página")
            .focus();
        harness.run();
        let (release, held) = mpsc::channel::<()>();
        harness.state_mut().timeline_read.start(move || {
            let _ = held.recv();
            Ok(synthetic_timeline())
        });
        harness.run_steps(3);

        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Próxima página")
                .is_focused()
        );
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Próxima página")
                .accesskit_node()
                .is_disabled()
        );
        harness.get_by_role_and_label(Role::Status, "Carregando dados do cofre…");
        drop(release);
    }

    #[test]
    fn timeline_refuses_an_unusable_date_and_says_why() {
        let mut app = timeline_app();
        app.timeline_draft.date_from = "ontem".to_owned();
        let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        harness.get_by_role_and_label(Role::Status, "Use datas no formato AAAA-MM-DD.");
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Filtrar")
                .accesskit_node()
                .is_disabled()
        );
    }

    #[test]
    fn date_filter_hints_have_aa_contrast_in_light_and_dark_themes() {
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let mut harness = Harness::builder()
                .with_size(egui::vec2(1280.0, 800.0))
                .with_theme(theme)
                .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), timeline_app());
            harness.run();

            let image = harness.render().expect("render the date fields");
            let color_at = |x, y| {
                let pixel = image.get_pixel(x, y);
                egui::Color32::from_rgba_unmultiplied(pixel[0], pixel[1], pixel[2], pixel[3])
            };
            for label in ["Data inicial", "Data final"] {
                let field = harness.get_by_role_and_label(Role::TextInput, label);
                assert_eq!(field.accesskit_node().placeholder(), Some("AAAA-MM-DD"));
                let rect = field.rect();
                let left = rect.left().floor() as u32 + 6;
                let right = rect.right().ceil() as u32;
                let center_y = rect.center().y.floor() as u32;
                let background = color_at(right - 8, center_y);
                let ratio = (center_y.saturating_sub(4)..(center_y + 5).min(image.height()))
                    .map(|y| {
                        (left..(left + 120).min(right - 8))
                            .map(|x| text_contrast_ratio(color_at(x, y), background))
                            .fold(1.0_f32, f32::max)
                    })
                    .fold(1.0_f32, f32::max);
                assert!(
                    ratio >= 4.5,
                    "{label} hint contrast is {ratio}:1 in {theme:?} theme"
                );
            }
        }
    }

    fn text_contrast_ratio(first: egui::Color32, second: egui::Color32) -> f32 {
        let luminance = |color: egui::Color32| {
            let [red, green, blue, _] = color.to_srgba_unmultiplied();
            let linear = |value: u8| {
                let value = f32::from(value) / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue)
        };
        let (first, second) = (luminance(first), luminance(second));
        (first.max(second) + 0.05) / (first.min(second) + 0.05)
    }

    #[test]
    fn another_vault_starts_with_clear_timeline_filters() {
        let mut app = timeline_app();
        app.timeline_query.person = "bob".to_owned();
        app.timeline_query.location = "Recife".to_owned();
        app.timeline_draft.location = "Recife".to_owned();

        app.load_root(PathBuf::from("C:/synthetic-missing-vault"));
        assert_eq!(app.timeline_query.person, "bob");
        assert_eq!(app.timeline_query.location, "Recife");
        app.load_root(PathBuf::from("C:/synthetic-other-vault"));
        assert_eq!(app.timeline_query, TimelineQuery::default());
        assert_eq!(app.timeline_draft, TimelineQuery::default());
    }

    #[test]
    fn refreshing_a_vault_off_timeline_does_not_start_or_publish_a_timeline_read() {
        let (release, held) = mpsc::channel::<()>();
        let (queued_started, queued_starts) = mpsc::channel::<()>();
        let mut app = DesktopApp::default();
        app.timeline_read.start(move || {
            let _ = held.recv();
            Ok(repeated_timeline("old-vault"))
        });
        app.timeline_read.start(move || {
            let _ = queued_started.send(());
            Ok(repeated_timeline("superseded-vault"))
        });
        app.load_root_with(
            PathBuf::from("C:/synthetic-new-vault"),
            |_| Ok(DashboardData::default()),
            |_| Ok(synthetic_health()),
        );
        let scheduled_offscreen_read = app.timeline_read.queued.is_some();
        let mut harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        release
            .send(())
            .expect("release the old-vault timeline read");
        step_until(&mut harness, |app| !app.timeline_read.pending());

        assert!(
            !scheduled_offscreen_read,
            "refreshing a vault outside Timeline must cancel queued catalog reads"
        );
        assert!(queued_starts.try_recv().is_err());
        assert_eq!(harness.state().timeline, None);
    }

    #[test]
    fn opening_and_refreshing_timeline_schedule_the_latest_read() {
        let root = PathBuf::from("C:/synthetic-vault");
        let mut app = DesktopApp::default();
        app.load_root_with(
            root.clone(),
            |_| Ok(DashboardData::default()),
            |_| Ok(synthetic_health()),
        );
        let started_on_dashboard = app.timeline_read.pending();
        let mut harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);
        step_until(&mut harness, |app| !app.timeline_read.pending());

        let (release, held) = mpsc::channel::<()>();
        harness.state_mut().timeline_read.start(move || {
            let _ = held.recv();
            Ok(synthetic_timeline())
        });
        harness
            .get_by_role_and_label(Role::Button, "Linha do tempo")
            .click();
        harness.run_steps(1);
        let queued_on_open = harness.state().timeline_read.queued.is_some();
        harness.state_mut().timeline_read.queued = None;

        harness.state_mut().load_root_with(
            root,
            |_| Ok(DashboardData::default()),
            |_| Ok(synthetic_health()),
        );
        let queued_on_timeline_refresh = harness.state().timeline_read.queued.is_some();

        release
            .send(())
            .expect("release the in-flight timeline read");
        step_until(&mut harness, |app| !app.timeline_read.pending());

        assert!(
            !started_on_dashboard,
            "opening a vault on Dashboard must not read the timeline"
        );
        assert!(queued_on_open, "opening Timeline must request its catalog");
        assert!(
            queued_on_timeline_refresh,
            "refreshing from Timeline must immediately request its catalog"
        );
    }

    #[test]
    fn opening_timeline_does_not_duplicate_a_current_in_flight_read() {
        let (release, held) = mpsc::channel::<()>();
        let mut app = DesktopApp {
            dashboard_root: Some(PathBuf::from("C:/synthetic-vault")),
            ..DesktopApp::default()
        };
        app.timeline_read.start(move || {
            let _ = held.recv();
            Ok(synthetic_timeline())
        });
        let mut harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        harness
            .get_by_role_and_label(Role::Button, "Linha do tempo")
            .click();
        harness.run_steps(1);
        let duplicated_request = harness.state().timeline_read.queued.is_some();
        harness.state_mut().timeline_read.queued = None;

        release.send(()).expect("release the current timeline read");
        step_until(&mut harness, |app| {
            !app.timeline_read.pending() && app.timeline.is_some()
        });

        assert!(
            !duplicated_request,
            "opening Timeline must reuse a current in-flight catalog read"
        );
    }

    #[test]
    fn same_vault_refresh_keeps_a_missing_location_filter_visible_and_clearable() {
        let mut app = timeline_app();
        app.timeline_query.location = "Recife".to_owned();
        app.timeline_draft.location = "Recife".to_owned();
        app.timeline = Some(TimelineData {
            total: 0,
            page: 1,
            location_available: false,
            ..TimelineData::default()
        });
        let mut harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        harness.get_by_role_and_label(Role::TextInput, "Localização");
        harness
            .get_by_role_and_label(Role::Button, "Limpar")
            .click();
        harness.run_steps(3);

        assert_eq!(harness.state().timeline_query, TimelineQuery::default());
        assert_eq!(harness.state().timeline_draft, TimelineQuery::default());
    }

    #[test]
    fn new_filter_clear_and_vault_results_start_at_the_top_of_a_scrolled_timeline() {
        let mut app = timeline_app();
        app.timeline = Some(repeated_timeline("old"));
        let mut harness = Harness::builder()
            .with_size(egui::vec2(900.0, 620.0))
            .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);
        let old_first = "old-00. Vídeo · Data não identificada.";
        let old_last = "old-19. Vídeo · Data não identificada.";
        let top = harness
            .get_by_role_and_label(Role::Label, old_first)
            .rect()
            .top();

        harness.get_by_role_and_label(Role::Label, old_last).focus();
        harness.run();
        let scrolled_top = harness
            .get_by_role_and_label(Role::Label, old_first)
            .rect()
            .top();
        assert!(scrolled_top < top, "the list should start scrolled");

        let (release_filtered, held_filtered) = mpsc::channel::<()>();
        {
            let app = harness.state_mut();
            app.timeline_query.person = "Alice Smith".to_owned();
            app.timeline_read.start(move || {
                let _ = held_filtered.recv();
                Ok(repeated_timeline("filtered"))
            });
        }
        harness.run_steps(3);
        release_filtered
            .send(())
            .expect("release the filtered timeline read");
        step_until(&mut harness, |app| {
            app.timeline
                .as_ref()
                .is_some_and(|data| data.items[0].title == "filtered-00")
        });
        let filtered_first = harness
            .get_by_role_and_label(
                Role::Label,
                "filtered-00. Vídeo · Data não identificada.",
            )
            .rect()
            .top();
        assert!(
            (filtered_first - top).abs() < 1.0,
            "new filter results should begin at the top: {filtered_first} vs {top}"
        );

        let filtered_last = harness.get_by_role_and_label(
            Role::Label,
            "filtered-19. Vídeo · Data não identificada.",
        );
        filtered_last.focus();
        harness.run();

        let (release_cleared, held_cleared) = mpsc::channel::<()>();
        {
            let app = harness.state_mut();
            app.timeline_query = TimelineQuery::default();
            app.timeline_read.start(move || {
                let _ = held_cleared.recv();
                Ok(repeated_timeline("cleared"))
            });
        }
        harness.run_steps(3);
        release_cleared
            .send(())
            .expect("release the cleared timeline read");
        step_until(&mut harness, |app| {
            app.timeline
                .as_ref()
                .is_some_and(|data| data.items[0].title == "cleared-00")
        });
        let cleared_first = harness
            .get_by_role_and_label(
                Role::Label,
                "cleared-00. Vídeo · Data não identificada.",
            )
            .rect()
            .top();
        assert!(
            (cleared_first - top).abs() < 1.0,
            "cleared filters should begin at the top: {cleared_first} vs {top}"
        );
        harness
            .get_by_role_and_label(
                Role::Label,
                "cleared-19. Vídeo · Data não identificada.",
            )
            .focus();
        harness.run();

        let (release_vault, held_vault) = mpsc::channel::<()>();
        {
            let app = harness.state_mut();
            app.dashboard_root = Some(PathBuf::from("C:/synthetic-other-vault"));
            app.timeline_query = TimelineQuery::default();
            app.timeline = None;
            app.timeline_read.start(move || {
                let _ = held_vault.recv();
                Ok(repeated_timeline("other-vault"))
            });
        }
        harness.run_steps(3);
        release_vault
            .send(())
            .expect("release the other vault timeline read");
        step_until(&mut harness, |app| {
            app.timeline
                .as_ref()
                .is_some_and(|data| data.items[0].title == "other-vault-00")
        });

        let vault_first = harness
            .get_by_role_and_label(
                Role::Label,
                "other-vault-00. Vídeo · Data não identificada.",
            )
            .rect()
            .top();
        assert!(
            (vault_first - top).abs() < 1.0,
            "new vault results should begin at the top: {vault_first} vs {top}"
        );
    }

    #[test]
    fn keyboard_focus_walks_a_timeline_page_inside_the_minimum_window() {
        let mut app = timeline_app();
        let data = app.timeline.as_mut().expect("synthetic timeline");
        let event = data.items[2].clone();
        data.items = (0..PAGE_SIZE)
            .map(|index| TimelineItem {
                title: format!("synthetic-{index:02}"),
                ..event.clone()
            })
            .collect();
        let mut harness = Harness::builder()
            .with_size(egui::vec2(900.0, 620.0))
            .build_ui_state(
                |ui, app: &mut DesktopApp| {
                    let viewport_right = ui.max_rect().right();
                    app.ui(ui);
                    assert!(
                        ui.min_rect().right() <= viewport_right,
                        "the timeline is wider than the window"
                    );
                },
                app,
            );
        let last = "synthetic-19. Vídeo · Data não identificada.";

        // Navigation, header actions, filters, paging and each row's actions come first.
        for _ in 0..200 {
            harness.key_press(egui::Key::Tab);
            // A focused timeline row requests scrolling; let egui apply that before the next Tab.
            harness.run_steps(2);
            if harness
                .get_by_role_and_label(Role::Label, last)
                .is_focused()
            {
                break;
            }
        }

        let row = harness.get_by_role_and_label(Role::Label, last);
        assert!(
            row.is_focused(),
            "the last event should be reachable by Tab"
        );
        assert!(
            row.rect().bottom() <= 620.0,
            "the focused event should be scrolled into view: {:?}",
            row.rect()
        );
    }

    #[test]
    fn timeline_screen_has_a_1280_pixel_render() {
        for (theme, name) in [
            (egui::Theme::Light, "timeline-light-1280x800.png"),
            (egui::Theme::Dark, "timeline-dark-1280x800.png"),
        ] {
            let mut harness = Harness::builder()
                .with_size(egui::vec2(1280.0, 800.0))
                .with_theme(theme)
                .build_ui_state(
                    |ui, app: &mut DesktopApp| {
                        egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                    },
                    timeline_app(),
                );
            harness.run();

            let image = harness.render().expect("render the timeline screen");
            assert_eq!(image.dimensions(), (1280, 800));
            if let Some(path) = evidence_path(name) {
                image.save(path).expect("save desktop screenshot evidence");
            }
        }
    }

    #[test]
    fn timeline_expanded_copy_has_a_1280_pixel_render() {
        for (theme, name) in [
            (egui::Theme::Light, "timeline-copy-light-1280x800.png"),
            (egui::Theme::Dark, "timeline-copy-dark-1280x800.png"),
        ] {
            let mut harness = Harness::builder()
                .with_size(egui::vec2(1280.0, 800.0))
                .with_theme(theme)
                .build_ui_state(
                    |ui, app: &mut DesktopApp| {
                        egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                    },
                    timeline_app(),
                );
            harness.step();
            harness.get_by_label("Outras cópias arquivadas (1)").click();
            harness.run();

            let image = harness.render().expect("render the expanded copy");
            assert_eq!(image.dimensions(), (1280, 800));
            if let Some(path) = evidence_path(name) {
                image.save(path).expect("save desktop screenshot evidence");
            }
        }
    }

    #[test]
    fn timeline_message_detail_has_a_1280_pixel_render() {
        for (theme, name) in [
            (egui::Theme::Light, "timeline-message-light-1280x800.png"),
            (egui::Theme::Dark, "timeline-message-dark-1280x800.png"),
        ] {
            let mut app = open_message_app();
            app.message_origin = Some(TimelineDetail::Gmail(7));
            render_evidence(app, theme, (1280, 800), 0, name);
        }
    }

    fn gmail_app() -> DesktopApp {
        DesktopApp {
            screen: Screen::Gmail,
            dashboard_root: Some(PathBuf::from("C:/synthetic-missing-vault")),
            gmail: Some(GmailData {
                items: vec![gmail::GmailSummary {
                    id: 7,
                    sender: "Ana <ana@example.invalid>".to_owned(),
                    subject: "Orçamento sintético".to_owned(),
                    snippet: "Segue o orçamento".to_owned(),
                    date: "Fri, 6 Feb 2026 10:00:00 -0300".to_owned(),
                    attachments: 1,
                    exists: true,
                    path: Some("C:/synthetic-vault/vault/mensagem.eml".to_owned()),
                }],
                total: 1,
                page: 1,
            }),
            ..DesktopApp::default()
        }
    }

    fn synthetic_message() -> GmailMessage {
        GmailMessage {
            id: 7,
            sender: "Ana <ana@example.invalid>".to_owned(),
            recipients: "bia@example.invalid".to_owned(),
            subject: "Orçamento sintético".to_owned(),
            date: "Fri, 6 Feb 2026 10:00:00 -0300".to_owned(),
            body: Some("Olá, segue o orçamento.".to_owned()),
            file: Some(PathBuf::from("C:/synthetic/vault/mensagem.eml")),
            attachments: vec![gmail::GmailAttachment {
                name: "orcamento.pdf".to_owned(),
                mime_type: "application/pdf".to_owned(),
                size_bytes: 1024,
                file: Some(PathBuf::from("C:/synthetic/vault/orcamento.pdf")),
            }],
            ..GmailMessage::default()
        }
    }

    fn open_message_app() -> DesktopApp {
        DesktopApp {
            opened: Some(7),
            message: Some(synthetic_message()),
            ..gmail_app()
        }
    }

    #[test]
    fn gmail_lists_messages_with_a_named_open_action() {
        let mut harness = harness_for(gmail_app());
        harness.step();

        harness.get_by_role_and_label(Role::Heading, "Gmail");
        harness.get_by_role_and_label(Role::Button, "Filtrar");
        harness.get_by_role_and_label(
            Role::Button,
            "Abrir mensagem: Orçamento sintético, de Ana <ana@example.invalid>, \
             Fri, 6 Feb 2026 10:00:00 -0300 · 1 anexo(s)",
        );
        harness.get_by_role_and_label(
            Role::Button,
            "Excluir do cofre: Orçamento sintético, de Ana <ana@example.invalid>, Fri, 6 Feb 2026 10:00:00 -0300",
        );
    }

    #[test]
    fn gmail_list_deletes_only_the_local_copy_after_a_short_confirmation() {
        let stored = "C:/synthetic-vault/vault/./mensagem.eml";
        let mut app = gmail_app();
        app.program = || Some(PathBuf::from("synthetic-localvault"));
        app.gmail.as_mut().expect("list").items[0].path = Some(stored.to_owned());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        app.actions.removal.runner = Arc::new(move |_, _, task, arguments| {
            let arguments = arguments
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect();
            seen.lock().expect("calls").push((task.command, arguments));
            Ok(crate::maintenance::Outcome {
                code: Some(1),
                output: "synthetic answer".to_owned(),
                log: PathBuf::from("synthetic.log"),
            })
        });
        let mut harness = harness_for(app);
        harness.step();

        let delete = "Excluir do cofre: Orçamento sintético, de Ana <ana@example.invalid>, Fri, 6 Feb 2026 10:00:00 -0300";
        harness.get_by_role_and_label(Role::Button, delete).click();
        for _ in 0..500 {
            harness.step();
            if harness.state().actions.removal.settled() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        harness.step();

        harness.get_by_role_and_label(
            Role::Heading,
            "Excluir a cópia local deste e-mail? \
             Orçamento sintético, de Ana <ana@example.invalid>, \
             Fri, 6 Feb 2026 10:00:00 -0300",
        );
        harness.get_by_label(
            "Orçamento sintético, de Ana <ana@example.invalid>, \
             Fri, 6 Feb 2026 10:00:00 -0300",
        );
        harness.get_by_label(
            "Apaga só a cópia local: o texto, o HTML e os anexos não compartilhados. \
             Compartilhados permanecem.",
        );
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Cancelar")
                .is_focused()
        );
        assert!(calls.lock().expect("calls").is_empty());

        harness
            .get_by_role_and_label(Role::Button, "Cancelar")
            .click();
        harness.step();
        assert!(calls.lock().expect("calls").is_empty());
        // Let the next frame lay the list out without the dismissed card before clicking again.
        harness.step();

        harness.get_by_role_and_label(Role::Button, delete).click();
        for _ in 0..500 {
            harness.step();
            if harness.state().actions.removal.settled() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        harness.step();
        harness
            .get_by_role_and_label(Role::Button, "Excluir")
            .click();
        for _ in 0..500 {
            harness.step();
            if harness.state().actions.removal.idle() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        harness.step();

        assert_eq!(
            *calls.lock().expect("calls"),
            [("delete-file", vec!["--".to_owned(), stored.to_owned()])]
        );
        let result = format!("Arquivo: {stored} — Resultado: terminou com erro (código 1).");
        harness.get_by_role_and_label(Role::Status, &result);
    }

    #[test]
    fn gmail_list_confirmation_names_the_chosen_row() {
        let mut app = gmail_app();
        app.program = || Some(PathBuf::from("synthetic-localvault"));
        let second_path = "C:/synthetic-vault/vault/segundo.eml";
        let list = app.gmail.as_mut().expect("list");
        list.items.push(gmail::GmailSummary {
            id: 8,
            sender: "Caio <caio@example.invalid>".to_owned(),
            subject: "Contrato sintético".to_owned(),
            snippet: "Assinado".to_owned(),
            date: "Sat, 7 Feb 2026 11:00:00 -0300".to_owned(),
            path: Some(second_path.to_owned()),
            ..list.items[0].clone()
        });
        list.total = 2;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        app.actions.removal.runner = Arc::new(move |_, _, task, arguments| {
            let arguments = arguments
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect();
            seen.lock().expect("calls").push((task.command, arguments));
            Ok(crate::maintenance::Outcome {
                code: Some(1),
                output: "synthetic answer".to_owned(),
                log: PathBuf::from("synthetic.log"),
            })
        });
        let mut harness = harness_for(app);
        harness.step();

        let target = "Contrato sintético, de Caio <caio@example.invalid>, \
                      Sat, 7 Feb 2026 11:00:00 -0300";
        harness
            .get_by_role_and_label(Role::Button, &format!("Excluir do cofre: {target}"))
            .click();
        for _ in 0..500 {
            harness.step();
            if harness.state().actions.removal.settled() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        harness.step();

        harness.get_by_role_and_label(
            Role::Heading,
            &format!("Excluir a cópia local deste e-mail? {target}"),
        );
        harness.get_by_label(target);
        harness
            .get_by_role_and_label(Role::Button, "Excluir")
            .click();
        for _ in 0..500 {
            harness.step();
            if harness.state().actions.removal.idle() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        harness.step();

        assert_eq!(
            *calls.lock().expect("calls"),
            [("delete-file", vec!["--".to_owned(), second_path.to_owned()])]
        );
    }

    #[test]
    fn a_successful_gmail_list_deletion_refreshes_the_list() {
        let (mut app, _, _) = vault_app(Screen::Gmail, "gmail-list-delete");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let index = synthetic_index(&root);
        std::fs::create_dir_all(root.join("vault")).expect("synthetic vault folder");
        let eml = root.join("vault/mensagem.eml");
        std::fs::write(&eml, b"Subject: x\r\n\r\ncorpo\r\n").expect("synthetic message file");
        let stored = eml.to_string_lossy().into_owned();
        index
            .execute(
                "INSERT INTO gmail_messages
                 (id, subject, sender, message_date, eml_path, snippet)
                 VALUES (1, 'Orçamento sintético', 'Ana <ana@example.invalid>',
                         'Fri, 6 Feb 2026 10:00:00 -0300', ?1, 'Segue')",
                [&stored],
            )
            .expect("index synthetic message");
        app.gmail = Some(read_gmail(&root, &GmailQuery::default()).expect("read synthetic mail"));
        drop(index);

        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let database = root.join("db/localvault.sqlite");
        app.actions.removal.runner = Arc::new(move |_, _, task, arguments| {
            let arguments = arguments
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect();
            seen.lock().expect("calls").push((task.command, arguments));
            let index = rusqlite::Connection::open(&database).expect("open synthetic index");
            index
                .execute("DELETE FROM gmail_messages WHERE id = 1", [])
                .expect("delete synthetic message");
            Ok(crate::maintenance::Outcome {
                code: Some(0),
                output: "Removed 1 item(s).".to_owned(),
                log: PathBuf::from("synthetic.log"),
            })
        });

        let mut harness = harness_for(app);
        harness.step();
        let delete = "Excluir do cofre: Orçamento sintético, de Ana <ana@example.invalid>, Fri, 6 Feb 2026 10:00:00 -0300";
        harness.get_by_role_and_label(Role::Button, delete).click();
        for _ in 0..500 {
            harness.step();
            if harness.state().actions.removal.settled() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        harness.step();
        harness
            .get_by_role_and_label(Role::Button, "Excluir")
            .click();
        for _ in 0..500 {
            harness.step();
            if harness.state().actions.removal.idle() && !harness.state().gmail_read.pending() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        harness.step();

        assert_eq!(
            *calls.lock().expect("calls"),
            [("delete-file", vec!["--".to_owned(), stored])]
        );
        assert!(
            harness
                .query_by_role_and_label(Role::Button, delete)
                .is_none()
        );
        harness.get_by_label("Nenhum e-mail encontrado com esses filtros.");
        drop(harness);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn gmail_list_without_an_index_path_offers_no_delete() {
        let mut app = gmail_app();
        app.gmail.as_mut().expect("list").items[0].path = None;
        let mut harness = harness_for(app);
        harness.step();

        assert!(
            harness
                .query_by_role_and_label(
                    Role::Button,
                    "Excluir do cofre: Orçamento sintético, de Ana <ana@example.invalid>, Fri, 6 Feb 2026 10:00:00 -0300",
                )
                .is_none()
        );
    }

    // Presses the focused pager button while another read holds the reader, so that the page asked
    // for stays pending until the returned sender is used.
    fn turn_gmail_page(harness: &mut Harness<'_, DesktopApp>, button: &str) -> mpsc::Sender<()> {
        let (release, held) = mpsc::channel::<()>();
        harness.state_mut().gmail_read.start(move || {
            let _ = held.recv();
            Err(DashboardError::IndexUnreadable)
        });
        harness.get_by_role_and_label(Role::Button, button).focus();
        harness.step();
        harness.key_press(egui::Key::Enter);
        harness.run_steps(3);
        release
    }

    fn assert_pager_held(harness: &Harness<'_, DesktopApp>, button: &str) {
        let button = harness.get_by_role_and_label(Role::Button, button);
        assert!(button.is_focused());
        assert!(button.accesskit_node().is_disabled());
        harness.get_by_role_and_label(Role::Status, "Carregando dados do cofre…");
    }

    fn paged_gmail_app() -> DesktopApp {
        let mut app = gmail_app();
        app.gmail.as_mut().expect("list").total = gmail::PAGE_SIZE * 3;
        app
    }

    #[test]
    fn gmail_paging_keeps_keyboard_focus_while_the_page_is_read() {
        let mut harness = harness_for(paged_gmail_app());
        harness.step();

        let release = turn_gmail_page(&mut harness, "Próxima página");
        assert_pager_held(&harness, "Próxima página");
        let mut second = paged_gmail_app().gmail.expect("list");
        second.page = 2;
        harness.state_mut().gmail_read.queued = Some(Box::new(move || Ok(second)));
        release.send(()).expect("release the second page");
        step_until(&mut harness, |app| !app.gmail_read.pending());
        harness.step();

        let release = turn_gmail_page(&mut harness, "Próxima página");
        assert_eq!(harness.state().gmail_query.page, 3);
        assert_pager_held(&harness, "Próxima página");
        drop(release);
    }

    #[test]
    fn a_failed_gmail_page_is_not_shown_as_the_old_one() {
        let mut harness = harness_for(paged_gmail_app());
        harness.step();

        let release = turn_gmail_page(&mut harness, "Próxima página");
        release.send(()).expect("release the held read");
        step_until(&mut harness, |app| !app.gmail_read.pending());
        harness.step();

        assert!(harness.state().gmail.is_none());
        assert!(harness.state().gmail_failed);
    }

    #[test]
    fn every_gmail_filter_is_wide_enough_to_read() {
        let mut harness = Harness::builder()
            .with_size(egui::vec2(900.0, 620.0))
            .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), gmail_app());
        harness.run();

        for label in ["Buscar", "Remetente", "Data inicial", "Data final"] {
            let width = harness
                .get_by_role_and_label(Role::TextInput, label)
                .rect()
                .width();
            assert!(width >= 140.0, "{label} is {width} wide");
        }
    }

    #[test]
    fn an_open_message_offers_save_and_default_open_for_email_files() {
        let mut harness = harness_for(open_message_app());
        harness.step();

        harness.get_by_label("Olá, segue o orçamento.");
        harness.get_by_role_and_label(Role::Button, "Salvar cópia: arquivo do e-mail");
        harness.get_by_role_and_label(Role::Button, "Abrir no aplicativo padrão: orcamento.pdf");
        harness
            .get_by_role_and_label(Role::Button, "Salvar cópia: orcamento.pdf")
            .click();
        harness.step();
        let request = harness.state_mut().actions.take_save_request();
        assert_eq!(
            request.map(|request| request.source),
            Some(PathBuf::from("C:/synthetic/vault/orcamento.pdf"))
        );

        press(&mut harness, "Voltar para a lista");
        assert!(harness.state().opened.is_none());
        assert!(harness.query_by_label("Olá, segue o orçamento.").is_none());
    }

    #[test]
    fn another_vault_closes_the_message_and_clears_the_gmail_filters() {
        let mut app = open_message_app();
        app.gmail_draft.text = "antigo".to_owned();
        app.gmail_query.text = "antigo".to_owned();

        app.load_root(PathBuf::from("C:/another-synthetic-vault"));

        assert!(app.opened.is_none());
        assert!(app.message.is_none());
        assert_eq!(app.gmail_draft, GmailQuery::default());
        assert_eq!(app.gmail_query, GmailQuery::default());
    }

    #[test]
    fn gmail_screen_has_a_1280_pixel_render_and_one_at_the_minimum_window() {
        for (width, height) in [(1280, 800), (900, 620)] {
            let size = format!("{width}x{height}");
            render_evidence(
                gmail_app(),
                egui::Theme::Dark,
                (width, height),
                0,
                &format!("gmail-dark-{size}.png"),
            );
            render_evidence(
                open_message_app(),
                egui::Theme::Light,
                (width, height),
                0,
                &format!("gmail-message-light-{size}.png"),
            );
        }
    }

    #[test]
    fn gmail_delete_confirmation_has_a_1280_pixel_render() {
        for (width, height) in [(1280_u16, 800_u16), (900, 620)] {
            let mut app = gmail_app();
            app.program = || Some(PathBuf::from("synthetic-localvault"));
            let mut harness = Harness::builder()
                .with_size(egui::vec2(f32::from(width), f32::from(height)))
                .with_theme(egui::Theme::Dark)
                .build_ui_state(
                    |ui, app: &mut DesktopApp| {
                        egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                    },
                    app,
                );
            harness.step();
            let delete = "Excluir do cofre: Orçamento sintético, de Ana <ana@example.invalid>, Fri, 6 Feb 2026 10:00:00 -0300";
            harness.get_by_role_and_label(Role::Button, delete).click();
            for _ in 0..500 {
                harness.step();
                if harness.state().actions.removal.settled() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            harness.step();
            harness.get_by_role_and_label(Role::Button, "Cancelar");
            let image = harness
                .render()
                .expect("render the Gmail list delete confirmation");
            assert_eq!(image.dimensions(), (u32::from(width), u32::from(height)));
            if let Some(path) = evidence_path(&format!("gmail-delete-dark-{width}x{height}.png")) {
                image.save(path).expect("save desktop screenshot evidence");
            }
        }
    }

    #[test]
    fn a_partial_or_unread_body_is_explained_and_the_file_still_offered() {
        let no_text = "Não há texto legível nesta mensagem.";
        for (body, gap, notice) in [
            (None, gmail::BodyGap::Cut, CUT_NOTICE),
            (Some("começo".to_owned()), gmail::BodyGap::Cut, CUT_NOTICE),
            (None, gmail::BodyGap::Unread, UNREAD_NOTICE),
        ] {
            let mut app = open_message_app();
            app.message = Some(GmailMessage {
                body,
                gap: Some(gap),
                ..synthetic_message()
            });
            let mut harness = harness_for(app);
            harness.step();

            harness.get_by_label(notice);
            assert!(harness.query_by_label(no_text).is_none());
            harness.get_by_role_and_label(Role::Button, "Salvar c\u{00f3}pia: arquivo do e-mail");
        }
    }

    // Opens the row and goes back, both with the keyboard.
    fn open_and_return(harness: &mut Harness<'_, DesktopApp>, row: &str) {
        harness.get_by_role_and_label(Role::Button, row).focus();
        for _ in 0..2 {
            harness.step();
            harness.key_press(egui::Key::Enter);
            harness.step();
            harness.step();
        }
        assert!(harness.state().opened.is_none());
    }

    #[test]
    fn leaving_a_message_returns_focus_to_its_row() {
        let mut app = gmail_app();
        let data = app.gmail.as_mut().expect("list");
        for (id, subject) in [(8, "Segunda"), (9, "Terceira")] {
            let mut item = data.items[0].clone();
            (item.id, item.subject) = (id, subject.to_owned());
            data.items.push(item);
        }
        let row = |subject: &str| {
            format!(
                "Abrir mensagem: {subject}, de Ana <ana@example.invalid>, \
                 Fri, 6 Feb 2026 10:00:00 -0300 · 1 anexo(s)"
            )
        };
        let delete = |subject: &str| {
            format!(
                "Excluir do cofre: {subject}, de Ana <ana@example.invalid>, \
                 Fri, 6 Feb 2026 10:00:00 -0300"
            )
        };
        let mut harness = harness_for(app);
        harness.step();

        open_and_return(&mut harness, &row("Segunda"));
        assert!(
            harness
                .get_by_role_and_label(Role::Button, &row("Segunda"))
                .is_focused()
        );

        harness.key_press(egui::Key::Tab);
        harness.step();
        assert!(
            harness
                .get_by_role_and_label(Role::Button, &delete("Segunda"))
                .is_focused()
        );

        harness.key_press(egui::Key::Tab);
        harness.step();
        assert!(
            harness
                .get_by_role_and_label(Role::Button, &row("Terceira"))
                .is_focused()
        );
    }

    #[test]
    fn leaving_a_message_gone_from_the_list_focuses_the_filter_button() {
        let mut app = open_message_app();
        app.gmail.as_mut().expect("list").items.clear();
        let mut harness = harness_for(app);
        harness.step();

        press(&mut harness, "Voltar para a lista");

        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Filtrar")
                .is_focused()
        );
    }

    // A read of the open message that only ends when the test releases it.
    fn held_message_app() -> (DesktopApp, mpsc::Sender<()>) {
        let (release, held) = mpsc::channel::<()>();
        let mut app = DesktopApp {
            message: None,
            dashboard_root: Some(PathBuf::from("C:/synthetic-vault-that-does-not-exist")),
            ..open_message_app()
        };
        app.message_read.start(move || {
            let _ = held.recv();
            Ok(synthetic_message())
        });
        (app, release)
    }

    fn finish_message_reads(app: &mut DesktopApp) {
        let context = egui::Context::default();
        for _ in 0..500 {
            app.poll_reads(&context);
            assert!(app.message.is_none(), "a left message must not come back");
            if !app.message_read.pending() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the message read did not finish");
    }

    #[test]
    fn a_message_opened_after_closing_one_waits_for_the_read_under_way() {
        let (mut app, release) = held_message_app();
        app.close_message();
        app.open_message(8);
        app.close_message();
        app.open_message(9);

        assert!(
            app.message_read.queued.is_some(),
            "only one message may be read at a time"
        );
        release.send(()).expect("release");
        finish_message_reads(&mut app);
    }

    #[test]
    fn a_closed_message_ignores_the_read_that_finishes_later() {
        let (mut app, release) = held_message_app();
        app.close_message();
        release.send(()).expect("release");
        finish_message_reads(&mut app);
    }

    #[test]
    fn refreshing_the_vault_waits_for_the_gmail_read_under_way() {
        let (release, held) = mpsc::channel::<()>();
        let root = PathBuf::from("C:/synthetic-vault-that-does-not-exist");
        let mut app = DesktopApp {
            dashboard_root: Some(root.clone()),
            ..gmail_app()
        };
        app.gmail_read.start(move || {
            let _ = held.recv();
            Err(DashboardError::IndexUnreadable)
        });

        app.load_root(root);

        assert!(
            app.gmail_read.queued.is_some(),
            "a refresh must not start a second Gmail read"
        );
        release.send(()).expect("release");
    }

    #[test]
    fn a_message_of_a_new_vault_does_not_wait_for_the_old_one() {
        let (mut app, release) = held_message_app();

        app.load_root(PathBuf::from(
            "C:/other-synthetic-vault-that-does-not-exist",
        ));
        app.open_message(8);

        assert!(
            app.message_read.queued.is_none(),
            "a read stuck on the old vault must not hold the new one"
        );
        release.send(()).ok();
    }

    fn photo(id: i64, name: &str, video: bool, file: Option<&str>) -> PhotoItem {
        PhotoItem {
            id,
            name: name.to_owned(),
            video,
            date: "2026-02-06 10:00:00".to_owned(),
            size_bytes: 2 * 1024 * 1024,
            album: "Férias".to_owned(),
            camera: "Canon".to_owned(),
            path: format!("C:/synthetic/vault/{name}"),
            file: file.map(PathBuf::from),
            ..PhotoItem::default()
        }
    }

    fn photos_app() -> DesktopApp {
        let mut app = DesktopApp {
            screen: Screen::Photos,
            dashboard_root: Some(PathBuf::from("C:/synthetic-missing-vault")),
            ..DesktopApp::default()
        };
        app.photos.data = Some(PhotoData {
            items: vec![
                photo(1, "praia.jpg", false, Some("C:/synthetic/vault/praia.jpg")),
                photo(2, "festa.mp4", true, Some("C:/synthetic/vault/festa.mp4")),
                photo(
                    3,
                    "estranho.exe",
                    false,
                    Some("C:/synthetic/vault/estranho.exe"),
                ),
            ],
            total: 3,
            page: 1,
            cameras: vec!["Canon".to_owned()],
            locations: Vec::new(),
        });
        // A preview already waiting, so the render shows one without any file.
        let (sender, receiver) = mpsc::channel();
        let rgba = [40, 120, 200, 255].repeat(240 * 160);
        sender
            .send((
                1,
                Some(Preview {
                    width: 240,
                    height: 160,
                    rgba,
                }),
            ))
            .expect("queue a preview");
        app.photos.incoming = Some(receiver);
        app
    }

    #[test]
    fn the_gallery_names_each_item_and_draws_its_preview() {
        let mut harness = harness_for(photos_app());
        harness.step();

        harness.get_by_role_and_label(Role::Heading, "Fotos e vídeos");
        harness.get_by_role_and_label(Role::Heading, "02/2026");
        harness.get_by_role_and_label(Role::Button, "Filtrar");
        harness.get_by_label("Prévia de praia.jpg");
        harness.get_by_role_and_label(Role::Button, "Abrir: festa.mp4, Vídeo, 2026-02-06 10:00:00");
    }

    #[test]
    fn an_item_shows_its_metadata_and_opens_only_when_asked() {
        static OPENED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
        let mut app = photos_app();
        app.photos.open = |path| {
            OPENED.lock().expect("record").push(path.to_owned());
            Ok(())
        };
        let mut harness = harness_for(app);
        harness.step();

        press(&mut harness, "Abrir: praia.jpg, Foto, 2026-02-06 10:00:00");
        harness.get_by_label("Câmera: Canon");
        assert!(OPENED.lock().expect("record").is_empty());
        press(&mut harness, "Abrir no aplicativo padrão");
        assert_eq!(
            *OPENED.lock().expect("record"),
            [PathBuf::from("C:/synthetic/vault/praia.jpg")]
        );

        press(&mut harness, "Voltar para a galeria");
        assert!(harness.state().photos.opened.is_none());
    }

    // Activates the focused button by keyboard.
    fn enter_on(harness: &mut Harness<'_, DesktopApp>, button: &str) {
        harness.get_by_role_and_label(Role::Button, button).focus();
        harness.step();
        harness.key_press(egui::Key::Enter);
        harness.run_steps(3);
    }

    fn assert_focused(harness: &Harness<'_, DesktopApp>, button: &str) {
        assert!(
            harness
                .get_by_role_and_label(Role::Button, button)
                .is_focused(),
            "{button} should keep the keyboard"
        );
    }

    fn paged_photos_app(page: usize) -> DesktopApp {
        let mut app = photos_app();
        let data = app.photos.data.as_mut().expect("gallery");
        data.total = crate::photos::PAGE_SIZE * 3;
        data.page = page;
        app
    }

    // Presses the focused pager button while another read holds the reader, so that the page asked
    // for stays pending until the returned sender is used.
    fn turn_photo_page(harness: &mut Harness<'_, DesktopApp>, button: &str) -> mpsc::Sender<()> {
        let (release, held) = mpsc::channel::<()>();
        harness.state_mut().photos.read.start(move || {
            let _ = held.recv();
            Err(DashboardError::IndexUnreadable)
        });
        enter_on(harness, button);
        release
    }

    fn finish_photo_page(
        harness: &mut Harness<'_, DesktopApp>,
        release: mpsc::Sender<()>,
        page: usize,
    ) {
        let data = paged_photos_app(page).photos.data.expect("gallery");
        harness.state_mut().photos.read.queued = Some(Box::new(move || Ok(data)));
        release.send(()).expect("release the page");
        step_until(harness, |app| !app.photos.read.pending());
        harness.run_steps(2);
    }

    #[test]
    fn gallery_paging_keeps_keyboard_focus_while_the_page_is_read_and_at_the_end() {
        let mut harness = harness_for(paged_photos_app(1));
        harness.step();

        for page in [2, 3] {
            let release = turn_photo_page(&mut harness, "Próxima página");
            assert_focused(&harness, "Próxima página");
            harness.get_by_role_and_label(Role::Status, "Carregando dados do cofre…");
            finish_photo_page(&mut harness, release, page);
        }

        // The last page disables "Próxima página".
        assert_focused(&harness, "Página anterior");
    }

    #[test]
    fn a_failed_gallery_page_is_not_shown_as_the_old_one() {
        let mut harness = harness_for(paged_photos_app(1));
        harness.step();

        let release = turn_photo_page(&mut harness, "Próxima página");
        release.send(()).expect("release the held read");
        step_until(&mut harness, |app| !app.photos.read.pending());
        harness.run_steps(2);

        assert!(harness.state().photos.data.is_none());
        assert!(harness.state().photos.failed);
        assert_focused(&harness, "Filtrar");
    }

    #[test]
    fn stepping_through_items_keeps_keyboard_focus_until_the_end() {
        let mut harness = harness_for(photos_app());
        harness.step();
        enter_on(&mut harness, "Abrir: praia.jpg, Foto, 2026-02-06 10:00:00");
        assert_focused(&harness, "Voltar para a galeria");

        enter_on(&mut harness, "Próxima");
        assert_eq!(harness.state().photos.opened, Some(2));
        assert_focused(&harness, "Próxima");
        harness.key_press(egui::Key::Enter);
        harness.run_steps(3);
        assert_eq!(harness.state().photos.opened, Some(3));
        assert_focused(&harness, "Voltar para a galeria");

        enter_on(&mut harness, "Anterior");
        assert_focused(&harness, "Anterior");
    }

    #[test]
    fn an_open_item_removed_by_a_refresh_hands_the_focus_to_the_filter_button() {
        let mut harness = harness_for(photos_app());
        harness.step();
        enter_on(&mut harness, "Abrir: praia.jpg, Foto, 2026-02-06 10:00:00");

        let mut data = photos_app().photos.data.expect("gallery");
        data.items.remove(0);
        harness.state_mut().photos.read.start(move || Ok(data));
        step_until(&mut harness, |app| !app.photos.read.pending());
        harness.run_steps(2);

        assert!(harness.state().photos.opened.is_none());
        assert_focused(&harness, "Filtrar");
    }

    #[test]
    fn a_file_that_fails_to_open_keeps_the_button_focused() {
        let mut app = photos_app();
        app.photos.open = |_| Err(std::io::ErrorKind::NotFound.into());
        let mut harness = harness_for(app);
        harness.step();
        enter_on(&mut harness, "Abrir: praia.jpg, Foto, 2026-02-06 10:00:00");

        enter_on(&mut harness, "Abrir no aplicativo padrão");

        assert!(harness.state().photos.open_failed);
        assert_focused(&harness, "Abrir no aplicativo padrão");
    }

    #[test]
    fn a_preview_read_late_is_not_shown_on_another_item() {
        let mut app = photos_app();
        let data = app.photos.data.as_mut().expect("gallery");
        data.items[1] = photo(2, "sumiu.jpg", false, None);
        app.open_photo(1);
        app.photos.large_read = Reader::new("lvault-photo-preview");
        let (release, held) = mpsc::channel::<()>();
        app.photos.large_read.start(move || {
            let _ = held.recv();
            let preview = Preview {
                width: 1,
                height: 1,
                rgba: vec![0, 0, 0, 255],
            };
            Ok((1, Some(preview)))
        });
        app.open_photo(2);
        let mut harness = harness_for(app);
        harness.step();

        // Nothing is being read for an item without a file.
        assert!(
            harness
                .query_by_label("Carregando dados do cofre…")
                .is_none()
        );
        release.send(()).expect("release the first preview");
        step_until(&mut harness, |app| !app.photos.large_read.pending());
        harness.step();

        assert!(harness.state().photos.large.is_none());
        harness.get_by_label("Prévia indisponível.");
    }

    #[test]
    fn an_executable_in_the_photo_catalog_is_never_offered_for_external_opening() {
        let mut app = photos_app();
        app.open_photo(3);
        let mut harness = harness_for(app);
        harness.step();

        harness.get_by_role_and_label(Role::Button, "Mostrar na pasta: estranho.exe");
        assert!(
            harness
                .query_by_label("Abrir no aplicativo padrão")
                .is_none()
        );
    }

    #[test]
    fn another_vault_closes_the_item_and_clears_the_photo_filters() {
        let mut app = photos_app();
        app.open_photo(1);
        app.photos.draft.text = "antigo".to_owned();
        app.photos.query.text = "antigo".to_owned();

        app.load_root(PathBuf::from("C:/another-synthetic-vault"));

        assert!(app.photos.opened.is_none());
        assert!(app.photos.data.is_none());
        assert_eq!(app.photos.draft, PhotoQuery::default());
        assert_eq!(app.photos.query, PhotoQuery::default());
    }

    #[test]
    fn photos_screen_has_a_1280_pixel_render_and_one_at_the_minimum_window() {
        for (width, height) in [(1280, 800), (900, 620)] {
            let size = format!("{width}x{height}");
            render_evidence(
                photos_app(),
                egui::Theme::Dark,
                (width, height),
                0,
                &format!("photos-dark-{size}.png"),
            );
            let mut app = photos_app();
            app.open_photo(1);
            render_evidence(
                app,
                egui::Theme::Light,
                (width, height),
                0,
                &format!("photo-item-light-{size}.png"),
            );
        }
    }

    fn synthetic_history(runs: i64) -> HistoryData {
        HistoryData {
            runs: (1..=runs)
                .rev()
                .map(|id| HistoryRun {
                    id,
                    source: "gmail".to_owned(),
                    mode: "api".to_owned(),
                    status: "warning".to_owned(),
                    started_at: "2026-01-02T03:04:05+00:00".to_owned(),
                    imported: 4,
                    duplicates: 2,
                    failed: 1,
                    storage_added: 1_572_864,
                    warnings: vec!["aviso sintético".to_owned()],
                    ..HistoryRun::default()
                })
                .collect(),
            errors: vec![crate::history::HistoryError {
                source: "gmail".to_owned(),
                item: String::new(),
                error: "falha sintética".to_owned(),
            }],
        }
    }

    fn history_app(screen: Screen, runs: i64) -> DesktopApp {
        DesktopApp {
            screen,
            history: Some(synthetic_history(runs)),
            ..DesktopApp::default()
        }
    }

    #[test]
    fn backups_screen_lists_only_the_twenty_newest_runs() {
        let harness = Harness::new_ui_state(
            |ui, app: &mut DesktopApp| app.ui(ui),
            history_app(Screen::Backups, 21),
        );

        harness.get_by_role_and_label(
            Role::Label,
            "Execução 21: gmail · api. Situação: warning. \
             Início: 2026-01-02T03:04:05+00:00 · Fim: não registrado",
        );
        harness.get_by_label_contains("Execução 2: gmail");
        assert!(
            harness
                .query_by_label_contains("Execução 1: gmail")
                .is_none()
        );
    }

    #[test]
    fn reports_screen_speaks_counts_warnings_and_errors() {
        let harness = Harness::new_ui_state(
            |ui, app: &mut DesktopApp| app.ui(ui),
            history_app(Screen::Reports, 1),
        );

        harness.get_by_role_and_label(Role::Heading, "Histórico de execuções");
        harness.get_by_role_and_label(
            Role::Label,
            "Execução 1: gmail · api. Situação: warning. \
             Início: 2026-01-02T03:04:05+00:00 · Fim: não registrado. \
             Importados: 4 · Duplicados ignorados: 2 · Falhas: 1 · Adicionado: 1.50 MiB. \
             Aviso: aviso sintético",
        );
        harness.get_by_role_and_label(Role::Heading, "Erros recentes");
        harness.get_by_role_and_label(Role::Label, "Erro 1: gmail. não informado. falha sintética");
    }

    #[test]
    fn reports_counts_stay_on_one_line_at_the_initial_width() {
        let harness = Harness::builder()
            .with_size(egui::vec2(1280.0, 800.0))
            .build_ui_state(
                |ui, app: &mut DesktopApp| app.ui(ui),
                history_app(Screen::Reports, 1),
            );

        let counts = harness.get_by_role_and_label(
            Role::Label,
            "Importados: 4 · Duplicados ignorados: 2 · Falhas: 1 · Adicionado: 1.50 MiB",
        );
        assert!(
            counts.rect().height() < 24.0,
            "the counts wrapped: {:?}",
            counts.rect()
        );
    }

    #[test]
    fn keyboard_focus_scrolls_the_reports_to_the_last_error() {
        let mut harness = Harness::builder()
            .with_size(egui::vec2(900.0, 620.0))
            .build_ui_state(
                |ui, app: &mut DesktopApp| app.ui(ui),
                history_app(Screen::Reports, 12),
            );

        // Twelve navigation buttons, two header actions, twelve runs and one error.
        for _ in 0..27 {
            harness.key_press(egui::Key::Tab);
            harness.run();
        }

        let last = harness.get_by_label_contains("Erro 1: gmail. ");
        assert!(
            last.is_focused(),
            "the error row should be reachable by Tab"
        );
        assert!(
            last.rect().bottom() <= 620.0,
            "the focused row should be scrolled into view: {:?}",
            last.rect()
        );
    }

    #[test]
    fn a_long_error_can_be_opened_read_and_copied_from_the_keyboard() {
        let item = format!("C:/{}fim.eml", "pasta/".repeat(100));
        let message = format!("{}causa real", "rastro ".repeat(100));
        let mut app = history_app(Screen::Reports, 1);
        let error = &mut app.history.as_mut().expect("synthetic history").errors[0];
        error.item = item.clone();
        error.error = message.clone();
        let mut harness = Harness::builder()
            .with_size(egui::vec2(900.0, 620.0))
            .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);
        assert!(harness.query_by_label_contains("causa real").is_none());

        // Twelve navigation buttons, two header actions, one run, one error and then its details.
        for _ in 0..17 {
            harness.key_press(egui::Key::Tab);
            harness.run();
        }
        assert!(
            harness
                .get_by_label("Detalhes completos do erro 1")
                .is_focused()
        );
        harness.key_press(egui::Key::Space);
        harness.run();
        let full = format!("{item}\n{message}");
        harness.get_by_label(&full);

        harness.key_press(egui::Key::Tab);
        harness.run();
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Copiar caminho e mensagem")
                .is_focused()
        );
        // One frame for the press alone: the next frame's output would replace the command.
        harness.key_down(egui::Key::Space);
        harness.step();
        let copied = harness
            .output()
            .platform_output
            .commands
            .iter()
            .find_map(|command| match command {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            });
        assert_eq!(copied, Some(full));
    }

    #[test]
    fn warnings_left_out_of_a_row_are_offered_in_full() {
        let mut app = history_app(Screen::Reports, 1);
        app.history.as_mut().expect("synthetic history").runs[0].warnings =
            (1..=23).map(|number| format!("aviso {number}")).collect();
        let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        harness.get_by_label("Mais 3 aviso(s).");
        harness.get_by_label("Todos os avisos da execução 1");
    }

    #[test]
    fn history_screens_say_why_they_are_empty() {
        for screen in [Screen::Backups, Screen::Reports] {
            let closed = DesktopApp {
                screen,
                ..DesktopApp::default()
            };
            let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), closed);
            harness.get_by_role_and_label(Role::Heading, "Nenhum cofre aberto");

            let unreadable = DesktopApp {
                screen,
                dashboard_root: Some(PathBuf::from("C:/synthetic-vault")),
                ..DesktopApp::default()
            };
            let harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), unreadable);
            harness.get_by_role_and_label(Role::Heading, "Histórico indisponível");
        }
    }

    #[test]
    fn opening_a_vault_reads_its_history() {
        let mut app = DesktopApp {
            screen: Screen::Reports,
            history: Some(synthetic_history(1)),
            ..DesktopApp::default()
        };
        app.load_root_with(
            PathBuf::from("C:/synthetic-missing-vault"),
            |_| Ok(DashboardData::default()),
            |_| Ok(synthetic_health()),
        );
        assert!(app.history.is_none(), "another vault's history must go");
        assert!(app.history_read.pending());
        let mut harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        step_until(&mut harness, |app| !app.history_read.pending());
        harness.step();

        harness.get_by_role_and_label(Role::Heading, "Histórico indisponível");
    }

    #[test]
    fn each_history_screen_has_a_1280_pixel_render() {
        for (screen, name) in [
            (Screen::Backups, "backups-dark-1280x800.png"),
            (Screen::Reports, "reports-dark-1280x800.png"),
        ] {
            // Fewer runs than the list test, so a long error shows in the reports render.
            let mut app = history_app(screen, 3);
            let history = app.history.as_mut().expect("synthetic history");
            history.errors[0].item = format!("C:/{}fim.eml", "pasta/".repeat(100));
            app.dashboard_root = Some(PathBuf::from("C:/synthetic-vault"));
            app.dashboard = DashboardState::Loaded(DashboardData::default());
            let mut harness = Harness::builder()
                .with_size(egui::vec2(1280.0, 800.0))
                .with_theme(egui::Theme::Dark)
                .build_ui_state(
                    |ui, app: &mut DesktopApp| {
                        egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                    },
                    app,
                );
            harness.run();

            let image = harness.render().expect("render a history screen");
            assert_eq!(image.dimensions(), (1280, 800));
            if let Some(path) = evidence_path(name) {
                image.save(path).expect("save desktop screenshot evidence");
            }
        }
    }

    type Launches = Arc<Mutex<Vec<(PathBuf, BackupChoice)>>>;
    type Finish = Arc<Mutex<Option<mpsc::Sender<Option<i32>>>>>;

    // A loaded vault in an empty disposable folder, with a launcher that starts nothing.
    fn vault_app(screen: Screen, name: &str) -> (DesktopApp, Launches, Finish) {
        let root =
            std::env::temp_dir().join(format!("lvault-actions-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("logs")).expect("create disposable test root");
        let launches = Launches::default();
        let finish = Finish::default();
        let (seen, sender_slot) = (launches.clone(), finish.clone());
        let app = DesktopApp {
            screen,
            dashboard_root: Some(root),
            dashboard: DashboardState::Loaded(DashboardData::default()),
            history: Some(synthetic_history(2)),
            program: || Some(PathBuf::from("synthetic-localvault")),
            launcher: Arc::new(move |_, root, choice| {
                seen.lock()
                    .expect("launches")
                    .push((root.to_owned(), choice));
                let (sender, receiver) = mpsc::channel();
                *sender_slot.lock().expect("sender") = Some(sender);
                Ok(receiver)
            }),
            ..DesktopApp::default()
        };
        (app, launches, finish)
    }

    fn harness_for(app: DesktopApp) -> Harness<'static, DesktopApp> {
        Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app)
    }

    fn press(harness: &mut Harness<'_, DesktopApp>, label: &str) {
        harness.get_by_role_and_label(Role::Button, label).click();
        // Not `run`: a running backup keeps asking for another frame.
        harness.step();
        harness.step();
        settle(harness);
    }

    // Waits for the background search and start a press may have set off.
    fn settle(harness: &mut Harness<'_, DesktopApp>) {
        step_until(harness, |app| {
            app.preparing.is_none() && app.starting.is_none()
        });
        harness.step();
    }

    fn disabled(harness: &Harness<'_, DesktopApp>, label: &str) -> bool {
        harness
            .get_by_role_and_label(Role::Button, label)
            .accesskit_node()
            .is_disabled()
    }

    #[test]
    fn a_backup_is_confirmed_first_and_cancel_starts_nothing() {
        let (app, launches, _) = vault_app(Screen::Backups, "cancel");
        let mut harness = harness_for(app);

        press(&mut harness, "Somente Gmail");
        harness.get_by_role_and_label(Role::Heading, "Iniciar Somente Gmail?");
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Cancelar")
                .is_focused()
        );
        assert!(launches.lock().expect("launches").is_empty());

        press(&mut harness, "Cancelar");
        assert!(launches.lock().expect("launches").is_empty());
        assert!(!disabled(&harness, "Somente Gmail"));
    }

    #[test]
    fn a_confirmed_backup_starts_once_is_followed_and_reports_its_end() {
        let (app, launches, finish) = vault_app(Screen::Backups, "confirm");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let mut harness = harness_for(app);

        press(&mut harness, "Verificar cofre");
        press(&mut harness, "Iniciar");

        assert_eq!(
            *launches.lock().expect("launches"),
            [(root.clone(), BackupChoice::Verify)]
        );
        harness.get_by_role_and_label(
            Role::Status,
            "Em execução: Verificar cofre. Fechar a janela não interrompe.",
        );
        for choice in BackupChoice::ALL {
            assert!(disabled(&harness, choice.label()), "{}", choice.label());
        }

        // The runs are read again behind the list, which stays on screen.
        harness.state_mut().followed_at = Instant::now() - FOLLOW_INTERVAL;
        harness.step();
        assert!(harness.state().history.is_some());
        harness.get_by_label_contains("Execução 2: gmail");

        finish
            .lock()
            .expect("sender")
            .as_ref()
            .expect("started run")
            .send(Some(3))
            .expect("end the run");
        harness.step();
        harness.step();
        assert!(harness.state().running.is_none());
        assert_eq!(
            harness
                .state()
                .notice
                .as_ref()
                .map(|(_, notice)| notice.as_str()),
            Some("Verificar cofre terminou com erro (código 3). Veja o registro na pasta logs.")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_backup_is_not_started_while_another_one_holds_the_lock() {
        let (app, launches, _) = vault_app(Screen::Backups, "busy");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let mut harness = harness_for(app);

        press(&mut harness, "Somente Gmail");
        // The lock appears while the question is open.
        std::fs::write(root.join("logs/localvault_backup.lock"), "{}").expect("synthetic lock");
        press(&mut harness, "Iniciar");

        assert!(launches.lock().expect("launches").is_empty());
        harness.get_by_role_and_label(
            Role::Status,
            "Há um backup em andamento neste cofre. Aguarde para iniciar outro.",
        );
        assert!(disabled(&harness, "Somente Gmail"));
        assert!(!disabled(&harness, "Verificar cofre"));
        let _ = std::fs::remove_dir_all(root);
    }

    // The tables every screen reads, all empty.
    fn synthetic_index(root: &Path) -> rusqlite::Connection {
        std::fs::create_dir_all(root.join("db")).expect("synthetic index folder");
        let index = rusqlite::Connection::open(root.join("db/localvault.sqlite"))
            .expect("create synthetic index");
        index
            .execute_batch(
                "BEGIN;
                 CREATE TABLE gmail_messages (
                     id INTEGER PRIMARY KEY, gmail_id TEXT, subject TEXT, sender TEXT,
                     recipients TEXT, cc TEXT, bcc TEXT, message_date TEXT, raw_sha256 TEXT,
                     eml_path TEXT, snippet TEXT
                 );
                 CREATE TABLE gmail_attachments (
                     id INTEGER PRIMARY KEY, gmail_message_id INTEGER, path TEXT
                 );
                 CREATE TABLE photo_items (
                     id INTEGER PRIMARY KEY, filename TEXT, media_type TEXT, path TEXT,
                     google_metadata_date TEXT, exif_date TEXT, creation_date TEXT, sha256 TEXT,
                     file_size INTEGER, mime_type TEXT, width INTEGER, height INTEGER,
                     album TEXT, imported_at TEXT
                 );
                 CREATE TABLE files (
                     id INTEGER PRIMARY KEY, path TEXT, size INTEGER, media_type TEXT,
                     source TEXT, first_seen_at TEXT
                 );
                 CREATE TABLE backup_runs (
                     id INTEGER PRIMARY KEY, source TEXT, mode TEXT, status TEXT,
                     started_at TEXT, finished_at TEXT, imported_count INTEGER,
                     skipped_duplicates INTEGER, failed_count INTEGER, storage_added INTEGER,
                     warnings TEXT
                 );
                 CREATE TABLE import_errors (
                     id INTEGER PRIMARY KEY, source TEXT, item_path TEXT, error TEXT,
                     created_at TEXT
                 );
                 CREATE TABLE duplicate_groups (id INTEGER PRIMARY KEY, total_size INTEGER);
                 CREATE TABLE duplicate_files (group_id INTEGER, file_id INTEGER);
                 COMMIT;",
            )
            .expect("create synthetic schema");
        index
    }

    // What an import adds to the catalog.
    fn import_photo(root: &Path, index: &rusqlite::Connection, name: &str) {
        let path = root.join("vault").join(name);
        std::fs::create_dir_all(root.join("vault")).expect("synthetic vault folder");
        std::fs::write(&path, b"synthetic").expect("synthetic photo");
        let path = path.to_string_lossy().into_owned();
        index
            .execute(
                "INSERT INTO files (path, size, media_type, source, first_seen_at)
                 VALUES (?1, 9, 'photo', 'takeout', '2026-01-03')",
                [&path],
            )
            .expect("index the file");
        index
            .execute(
                "INSERT INTO photo_items (filename, media_type, path, creation_date)
                 VALUES (?1, 'photo', ?2, '2026-01-03')",
                [name, path.as_str()],
            )
            .expect("index the photo");
    }

    // Steps with the next look always due.
    fn follow_until(harness: &mut Harness<'_, DesktopApp>, done: impl Fn(&DesktopApp) -> bool) {
        let mut dashboard_was_loaded =
            matches!(&harness.state().dashboard, DashboardState::Loaded(_));
        for _ in 0..500 {
            harness.state_mut().followed_at = Instant::now() - FOLLOW_INTERVAL;
            harness.step();
            dashboard_was_loaded |= matches!(&harness.state().dashboard, DashboardState::Loaded(_));
            if dashboard_was_loaded {
                assert!(
                    harness
                        .query_by_label("Carregando dados do cofre…")
                        .is_none(),
                    "bringing a screen up to date must not blank it"
                );
            }
            if done(harness.state()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the external run was not picked up");
    }

    fn shows(app: &DesktopApp, name: &str) -> bool {
        let recent = matches!(&app.dashboard, DashboardState::Loaded(data)
            if data.recent_files.iter().any(|file| file.name == name));
        let timeline = app
            .timeline
            .as_ref()
            .is_some_and(|data| data.items.iter().any(|item| item.title == name));
        recent && timeline
    }

    #[test]
    fn what_an_external_backup_imports_reaches_every_screen() {
        let (mut app, _, _) = vault_app(Screen::Timeline, "stale");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let index = synthetic_index(&root);
        app.load_root(root.clone());
        let mut harness = harness_for(app);
        step_until(&mut harness, |app| {
            matches!(app.dashboard, DashboardState::Loaded(_))
                && app.history.is_some()
                && app.health.is_some()
                && app.timeline.is_some()
                && !app.timeline_read.pending()
        });
        harness.step();

        // A run that started and ended between two looks: only its record shows it happened.
        import_photo(&root, &index, "first.jpg");
        index
            .execute_batch(
                "INSERT INTO backup_runs VALUES
                     (1, 'photos', 'takeout', 'ok', '2026-01-03', '2026-01-03', 1, 0, 0, 9, NULL);",
            )
            .expect("record the external run");
        follow_until(&mut harness, |app| {
            shows(app, "first.jpg")
                && app
                    .health
                    .as_ref()
                    .is_some_and(|health| health.indexed_files == 1)
        });

        // And the end of one seen only through its lock.
        let lock = root.join("logs/localvault_backup.lock");
        std::fs::write(&lock, "{}").expect("synthetic lock");
        follow_until(&mut harness, |app| app.busy);
        import_photo(&root, &index, "second.jpg");
        std::fs::remove_file(&lock).expect("end the synthetic run");
        follow_until(&mut harness, |app| !app.busy && shows(app, "second.jpg"));
        drop(index);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn what_an_external_backup_changes_reaches_the_settings_screen() {
        let (mut app, _, _) = vault_app(Screen::Settings, "stale-settings");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let index = synthetic_index(&root);
        app.load_root(root.clone());
        let mut harness = harness_for(app);
        step_until(&mut harness, |app| {
            matches!(app.dashboard, DashboardState::Loaded(_))
                && app.history.is_some()
                && app.settings.is_some()
                && !app.settings_read.pending()
        });
        harness.step();

        std::fs::create_dir_all(root.join("config")).expect("synthetic config folder");
        std::fs::write(root.join("config/config.yaml"), "viewer: {port: 9000}")
            .expect("write synthetic config");
        index
            .execute_batch(
                "INSERT INTO backup_runs VALUES
                     (1, 'photos', 'takeout', 'ok', '2026-01-03', '2026-01-03', 1, 0, 0, 9, NULL);",
            )
            .expect("record the external run");
        follow_until(&mut harness, |app| {
            app.settings
                .as_ref()
                .and_then(|settings| settings.config.as_ref())
                .is_some_and(|config| config.port == 9000)
        });
        drop(index);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_end_of_a_run_started_here_keeps_every_screen_on_show() {
        let (mut app, _, _) = vault_app(Screen::Timeline, "ended");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let index = synthetic_index(&root);
        app.load_root(root.clone());
        let mut harness = harness_for(app);
        step_until(&mut harness, |app| {
            matches!(app.dashboard, DashboardState::Loaded(_))
                && app.history.is_some()
                && app.health.is_some()
                && app.timeline.is_some()
                && !app.timeline_read.pending()
                && app.settings.is_some()
        });
        let (sender, done) = mpsc::channel();
        harness.state_mut().running = Some(Running {
            choice: BackupChoice::Everything,
            root: root.clone(),
            done,
        });
        harness.step();

        import_photo(&root, &index, "imported.jpg");
        sender.send(Some(0)).expect("end the run");
        harness.step();

        let app = harness.state();
        assert!(app.running.is_none());
        assert!(matches!(app.dashboard, DashboardState::Loaded(_)));
        assert!(app.history.is_some() && app.health.is_some() && app.timeline.is_some());
        assert!(app.settings.is_some());
        assert!(
            harness
                .query_by_label("Carregando dados do cofre…")
                .is_none()
        );
        // `follow_until` fails on any loading card along the way.
        follow_until(&mut harness, |app| shows(app, "imported.jpg"));
        drop(index);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn active_and_error_status_messages_are_announced_politely() {
        use egui::accesskit::Live;

        let announced = |harness: &Harness<'_, DesktopApp>, text: &str| {
            let node = harness.get_by_role_and_label(Role::Status, text);
            assert_eq!(node.accesskit_node().live(), Live::Polite, "{text}");
        };

        let (mut app, _, _) = vault_app(Screen::Backups, "announced");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let (_sender, done) = mpsc::channel();
        app.running = Some(Running {
            choice: BackupChoice::Gmail,
            root: root.clone(),
            done,
        });
        let mut harness = harness_for(app);
        announced(
            &harness,
            "Em execução: Somente Gmail. Fechar a janela não interrompe.",
        );

        // A failed run remains visible as an error.
        harness.state_mut().running = None;
        harness.state_mut().notice = Some((
            root.clone(),
            "Somente Gmail terminou com erro (código 1). Veja o registro na pasta logs.".to_owned(),
        ));
        harness.step();
        announced(
            &harness,
            "Somente Gmail terminou com erro (código 1). Veja o registro na pasta logs.",
        );

        harness.state_mut().busy = true;
        harness.step();
        announced(
            &harness,
            "Há um backup em andamento neste cofre. Aguarde para iniciar outro.",
        );

        let mut app = DesktopApp::default();
        app.dashboard = DashboardState::Loading;
        app.dashboard_root = Some(root.clone());
        announced(&harness_for(app), "Carregando dados do cofre…");

        let mut app = timeline_app();
        app.timeline_draft.date_from = "ontem".to_owned();
        announced(&harness_for(app), "Use datas no formato AAAA-MM-DD.");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn successful_backup_runs_do_not_leave_a_normal_status_notice() {
        let (mut app, _, _) = vault_app(Screen::Backups, "success-notice");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let (sender, done) = std::sync::mpsc::channel();
        app.running = Some(Running {
            choice: BackupChoice::Gmail,
            root,
            done,
        });
        sender.send(Some(0)).expect("finish the run");

        app.follow_runs(&egui::Context::default());

        assert!(app.running.is_none());
        assert!(app.notice.is_none());
    }

    #[test]
    fn a_run_recorded_between_the_first_reads_reaches_every_screen() {
        let (mut app, _, _) = vault_app(Screen::Dashboard, "between");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let index = synthetic_index(&root);
        // The import is committed after the dashboard read its numbers; the history may or may not
        // have been read by then.
        let importing = root.clone();
        app.load_root_with(
            root.clone(),
            move |root| {
                let before = read_dashboard(root);
                let index = rusqlite::Connection::open(importing.join("db/localvault.sqlite"))
                    .expect("open synthetic index");
                import_photo(&importing, &index, "between.jpg");
                index
                    .execute_batch(
                        "INSERT INTO backup_runs VALUES
                             (1, 'photos', 'takeout', 'ok', '2026-01-03', '2026-01-03', 1, 0, 0,
                              9, NULL);",
                    )
                    .expect("record the run");
                before
            },
            crate::health::read_health,
        );
        let mut harness = harness_for(app);
        step_until(&mut harness, |app| {
            matches!(app.dashboard, DashboardState::Loaded(_))
                && app.history.is_some()
                && app.health.is_some()
        });

        follow_until(&mut harness, |app| {
            let dashboard = matches!(&app.dashboard, DashboardState::Loaded(data)
                if data.recent_files.iter().any(|file| file.name == "between.jpg"));
            dashboard
                && app
                    .history
                    .as_ref()
                    .is_some_and(|history| history.runs.len() == 1)
                && app
                    .health
                    .as_ref()
                    .is_some_and(|health| health.indexed_files == 1)
        });
        drop(index);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_failed_first_read_is_tried_again_without_the_user() {
        let (mut app, _, _) = vault_app(Screen::Backups, "retry");
        app.history = None;
        app.dashboard = DashboardState::Unavailable;
        let root = app.dashboard_root.clone().expect("synthetic root");
        let mut harness = harness_for(app);

        harness.state_mut().followed_at = Instant::now() - FOLLOW_INTERVAL;
        step_until(&mut harness, |app| app.history_failed);
        harness.step();
        harness.get_by_role_and_label(Role::Heading, "Histórico indisponível");

        let index = synthetic_index(&root);
        harness.state_mut().followed_at = Instant::now() - FOLLOW_INTERVAL;
        harness.step();
        // Trying again neither brings the loading card back nor disables the actions.
        assert!(
            harness
                .query_by_label("Carregando dados do cofre…")
                .is_none()
        );
        assert!(!disabled(&harness, "Atualizar"));
        step_until(&mut harness, |app| {
            app.history.is_some() && matches!(app.dashboard, DashboardState::Loaded(_))
        });
        harness.step();
        harness.get_by_role_and_label(Role::Button, "Somente Gmail");
        drop(index);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_backup_started_elsewhere_is_noticed_and_the_runs_are_read_after_it() {
        let (app, _, _) = vault_app(Screen::Backups, "external");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let lock = root.join("logs/localvault_backup.lock");
        let index = synthetic_index(&root);
        let mut harness = harness_for(app);
        assert!(!disabled(&harness, "Somente Gmail"));

        std::fs::write(&lock, "{}").expect("synthetic lock");
        harness.state_mut().followed_at = Instant::now() - FOLLOW_INTERVAL;
        step_until(&mut harness, |app| app.busy);
        harness.step();
        assert!(disabled(&harness, "Somente Gmail"));

        std::fs::remove_file(&lock).expect("end the synthetic run");
        index
            .execute_batch(
                "INSERT INTO backup_runs VALUES
                     (99, 'gmail', 'api', 'ok', '2026-01-03', '2026-01-03', 0, 0, 0, 0, NULL);",
            )
            .expect("record the external run");
        follow_until(&mut harness, |app| {
            !app.busy
                && app
                    .history
                    .as_ref()
                    .is_some_and(|history| history.runs.first().is_some_and(|run| run.id == 99))
        });
        drop(index);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_busy_vault_left_behind_does_not_make_the_next_one_busy() {
        let (app, launches, _) = vault_app(Screen::Backups, "busy-left");
        let first = app.dashboard_root.clone().expect("synthetic root");
        let (other, _, _) = vault_app(Screen::Backups, "busy-next");
        let next = other.dashboard_root.clone().expect("synthetic root");
        let index = synthetic_index(&next);
        let mut harness = harness_for(app);

        press(&mut harness, "Somente Gmail");
        std::fs::write(first.join("logs/localvault_backup.lock"), "{}").expect("synthetic lock");
        harness
            .get_by_role_and_label(Role::Button, "Iniciar")
            .click();
        harness.step();
        // The other vault is opened before the check for the first one is taken in.
        assert!(harness.state().starting.is_some());
        harness.state_mut().load_root(next.clone());
        step_until(&mut harness, |app| {
            app.starting.is_none() && matches!(app.dashboard, DashboardState::Loaded(_))
        });
        harness.step();

        assert!(launches.lock().expect("launches").is_empty());
        assert!(!harness.state().busy);
        assert!(!disabled(&harness, "Somente Gmail"));
        drop(index);
        let _ = std::fs::remove_dir_all(first);
        let _ = std::fs::remove_dir_all(next);
    }

    #[test]
    fn nothing_asked_about_a_vault_reaches_the_next_one() {
        let (release, held) = mpsc::channel::<()>();
        let (mut app, _, _) = vault_app(Screen::Backups, "left-reads");
        let first = app.dashboard_root.clone().expect("synthetic root");
        let held = Arc::new(Mutex::new(held));
        let waiting = held.clone();
        app.probe.start(move || {
            let _ = waiting.lock().expect("held").recv();
            Ok((true, None))
        });
        app.history_read.start(move || {
            let _ = held.lock().expect("held").recv();
            Ok(synthetic_history(1))
        });

        app.load_root(first.join("another-vault"));
        drop(release);
        let mut harness = harness_for(app);
        step_until(&mut harness, |app| {
            !app.probe.pending() && !app.history_read.pending()
        });

        assert!(!harness.state().busy);
        assert_eq!(harness.state().history, None);
        let _ = std::fs::remove_dir_all(first);
    }

    #[test]
    fn opening_another_vault_does_not_wait_for_the_settings_of_the_last_one() {
        let (release, held) = mpsc::channel::<()>();
        let (mut app, _, _) = vault_app(Screen::Settings, "left-settings");
        let first = app.dashboard_root.clone().expect("synthetic root");
        app.settings_read.start(move || {
            let _ = held.recv();
            Ok(synthetic_settings())
        });

        app.load_root(first.join("another-vault"));
        let mut harness = harness_for(app);
        // The first vault's read is still held: the next one's must not queue behind it.
        step_until(&mut harness, |app| !app.settings_read.pending());

        assert_eq!(harness.state().settings, None);
        drop(release);
        let _ = std::fs::remove_dir_all(first);
    }

    #[test]
    fn a_stuck_disk_of_the_previous_vault_does_not_hold_the_next_one() {
        const STUCK: Duration = Duration::from_secs(4);
        let (mut app, _, _) = vault_app(Screen::Backups, "stuck-left");
        let first = app.dashboard_root.clone().expect("synthetic root");
        let (other, _, _) = vault_app(Screen::Backups, "stuck-next");
        let next = other.dashboard_root.clone().expect("synthetic root");
        let index = synthetic_index(&next);
        let stalled = app.watch.stall(STUCK);

        let started = Instant::now();
        app.load_root(next.clone());
        let mut harness = harness_for(app);
        step_until(&mut harness, |app| {
            matches!(app.dashboard, DashboardState::Loaded(_))
                && app.history.is_some()
                && app.health.is_some()
                && app.settings.is_some()
        });

        assert!(
            started.elapsed() < STUCK / 2,
            "the next vault waited for the previous one"
        );
        stalled.join().expect("end the stall");
        drop(index);
        let _ = std::fs::remove_dir_all(first);
        let _ = std::fs::remove_dir_all(next);
    }

    #[test]
    fn a_start_still_under_way_elsewhere_says_why_the_buttons_are_off() {
        let (mut app, _, _) = vault_app(Screen::Backups, "starting-elsewhere");
        let root = app.dashboard_root.clone().expect("synthetic root");
        app.starting = Some((BackupChoice::Gmail, root.join("another-vault")));
        let harness = harness_for(app);

        harness.get_by_role_and_label(
            Role::Status,
            "Somente Gmail ainda está sendo iniciado em outro cofre.",
        );
        assert!(disabled(&harness, "Verificar cofre"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn looking_for_the_command_line_is_said_while_it_lasts() {
        let (mut app, _, _) = vault_app(Screen::Backups, "searching");
        let root = app.dashboard_root.clone().expect("synthetic root");
        app.preparing = Some((BackupChoice::Gmail, root.clone()));
        let harness = harness_for(app);

        harness.get_by_role_and_label(
            Role::Status,
            "Procurando a linha de comando para Somente Gmail…",
        );
        assert!(disabled(&harness, "Verificar cofre"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_result_of_a_check_is_shown_while_an_external_backup_goes_on() {
        let (app, _, finish) = vault_app(Screen::Backups, "check-and-busy");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let mut harness = harness_for(app);
        press(&mut harness, "Verificar cofre");
        press(&mut harness, "Iniciar");
        // Someone else starts a backup while the check runs.
        std::fs::write(root.join("logs/localvault_backup.lock"), "{}").expect("synthetic lock");
        follow_until(&mut harness, |app| app.busy);
        harness.step();
        harness.get_by_role_and_label(Role::Status, BUSY);

        finish
            .lock()
            .expect("sender")
            .as_ref()
            .expect("started run")
            .send(Some(2))
            .expect("end the run");
        harness.step();
        follow_until(&mut harness, |app| app.busy && app.running.is_none());
        harness.step();

        harness.get_by_role_and_label(Role::Status, BUSY);
        harness.get_by_role_and_label(
            Role::Status,
            "Verificar cofre terminou com erro (código 2). Veja o registro na pasta logs.",
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn backups_says_why_there_are_no_actions() {
        for (state, message) in [
            (DashboardState::Loading, ACTIONS_LOADING),
            (DashboardState::Unavailable, ACTIONS_UNAVAILABLE),
        ] {
            let (mut app, _, _) = vault_app(Screen::Backups, "no-actions");
            app.dashboard = state;
            let harness = harness_for(app);

            harness.get_by_role_and_label(Role::Status, message);
            assert!(harness.query_by_label("Somente Gmail").is_none());
            // The history already read stays.
            harness.get_by_label_contains("Execução 2: gmail");
        }
    }

    #[test]
    fn settings_keep_the_last_reading_of_what_cannot_be_read_now() {
        let (app, _, _) = vault_app(Screen::Settings, "settings-old");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let config = root.join("config/config.yaml");
        std::fs::create_dir_all(root.join("config")).expect("synthetic config folder");
        std::fs::write(&config, "viewer: {port: 9000}").expect("write synthetic config");
        let mut harness = harness_for(app);
        let row = "Rede: 127.0.0.1:9000";
        harness.state_mut().followed_at = Instant::now() - FOLLOW_INTERVAL;
        step_until(&mut harness, |app| app.settings.is_some());
        harness.step();
        assert!(harness.query_by_label(NOT_UPDATED).is_none());

        std::fs::remove_file(&config).expect("remove the config");
        std::fs::create_dir(&config).expect("something that cannot be read as the file");
        // The config is not part of the version: opening the screen is what reads it again.
        press(&mut harness, "Saúde");
        press(&mut harness, "Configuração");
        step_until(&mut harness, DesktopApp::shows_an_old_read);
        harness.step();

        harness.get_by_role_and_label(Role::Status, NOT_UPDATED);
        harness.get_by_role_and_label(Role::Label, row);

        harness.state_mut().load_root(root.join("another-vault"));
        assert!(!harness.state().shows_an_old_read());
        assert!(harness.state().settings.is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_refresh_that_cannot_read_the_settings_keeps_the_last_reading() {
        let (mut app, _, _) = vault_app(Screen::Settings, "settings-refresh");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let config = root.join("config/config.yaml");
        std::fs::create_dir_all(root.join("config")).expect("synthetic config folder");
        std::fs::write(&config, "viewer: {port: 9000}").expect("write synthetic config");
        app.load_root(root.clone());
        let mut harness = harness_for(app);
        step_until(&mut harness, |app| {
            app.settings.is_some() && !app.settings_read.pending()
        });
        harness.step();

        std::fs::remove_file(&config).expect("remove the config");
        std::fs::create_dir(&config).expect("something that cannot be read as the file");
        press(&mut harness, "Atualizar");
        step_until(&mut harness, |app| !app.settings_read.pending());
        harness.step();

        harness.get_by_role_and_label(Role::Status, NOT_UPDATED);
        harness.get_by_role_and_label(Role::Label, "Rede: 127.0.0.1:9000");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn opening_settings_reads_the_files_again() {
        let (app, _, _) = vault_app(Screen::Settings, "settings-reopen");
        let root = app.dashboard_root.clone().expect("synthetic root");
        std::fs::create_dir_all(root.join("config")).expect("synthetic config folder");
        let config = root.join("config/config.yaml");
        std::fs::write(&config, "viewer: {port: 9000}").expect("write synthetic config");
        // An index, so that the version stays the same and nothing else asks for a read.
        let index = synthetic_index(&root);
        let mut app = app;
        app.load_root(root.clone());
        let mut harness = harness_for(app);
        step_until(&mut harness, |app| {
            matches!(app.dashboard, DashboardState::Loaded(_))
                && app.settings.is_some()
                && !app.settings_read.pending()
        });
        harness.step();

        std::fs::write(&config, "viewer: {port: 9100}").expect("edit the config by hand");
        press(&mut harness, "Saúde");
        press(&mut harness, "Configuração");
        step_until(&mut harness, |app| !app.settings_read.pending());
        harness.step();

        harness.get_by_role_and_label(Role::Label, "Rede: 127.0.0.1:9100");
        drop(index);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn network_warnings_are_shown_only_in_the_configuration_editor() {
        let warnings = [
            "Atenção: a linha de comando recusa exposição não-loopback sem permitir a rede local.",
            "Atenção: exposição não-loopback sem TLS será recusada.",
        ];
        for (host, tls_enabled, allow_lan, warning) in [
            ("127.0.0.1", false, false, None),
            ("localhost", true, false, None),
            ("0.0.0.0", true, false, Some(warnings[0])),
            ("0.0.0.0", true, true, None),
            ("0.0.0.0", false, true, Some(warnings[1])),
        ] {
            let mut settings = synthetic_settings();
            let config = settings.config.as_mut().expect("config");
            config.host = host.to_owned();
            config.tls_enabled = tls_enabled;
            config.allow_lan = allow_lan;
            let mut harness = harness_for(settings_app(settings));

            harness.get_by_role_and_label(Role::Label, &format!("Rede: {host}:8787"));
            for warning in warnings {
                assert!(harness.query_by_label(warning).is_none());
            }
            press(&mut harness, "Editar configuração");
            for candidate in warnings {
                assert_eq!(
                    harness.query_by_label(candidate).is_some(),
                    warning == Some(candidate)
                );
            }
        }
    }

    #[test]
    fn sources_left_out_are_counted() {
        let mut settings = synthetic_settings();
        settings.config.as_mut().expect("config").more_sources = 4;
        let harness = harness_for(settings_app(settings));

        harness.get_by_label("Mais 4 fonte(s) não mostrada(s).");
    }

    #[test]
    fn settings_say_when_there_is_nothing_configured_to_list() {
        let mut settings = synthetic_settings();
        let config = settings.config.as_mut().expect("config");
        config.sources.clear();
        config.tasks.clear();
        let harness = harness_for(settings_app(settings));

        harness.get_by_label("Nenhuma fonte configurada.");
        harness.get_by_label("Nenhuma tarefa habilitada na configuração.");
    }

    #[test]
    fn every_screen_says_when_it_shows_an_old_read() {
        for screen in [
            Screen::Dashboard,
            Screen::Health,
            Screen::Backups,
            Screen::Gmail,
            Screen::Timeline,
            Screen::Photos,
            Screen::Reports,
        ] {
            // The root has no index, so every refresh fails.
            let (mut app, _, _) = vault_app(screen, "old-read");
            app.health = Some(synthetic_health());
            app.timeline = Some(synthetic_timeline());
            app.gmail = gmail_app().gmail;
            app.photos.data = photos_app().photos.data;
            let root = app.dashboard_root.clone().expect("synthetic root");
            let mut harness = harness_for(app);
            assert!(harness.query_by_label(NOT_UPDATED).is_none());

            harness.state_mut().followed_at = Instant::now() - FOLLOW_INTERVAL;
            step_until(&mut harness, DesktopApp::shows_an_old_read);
            harness.step();
            harness.get_by_role_and_label(Role::Status, NOT_UPDATED);

            harness.state_mut().load_root(root.join("another-vault"));
            assert!(!harness.state().shows_an_old_read());
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn dashboard_announces_when_it_shows_an_old_resilience_score() {
        let (mut app, _, _) = vault_app(Screen::Dashboard, "resilience-old-read");
        let root = app.dashboard_root.clone().expect("synthetic root");
        app.resilience.data = Some(resilience_view::fixture());
        app.resilience.failed = true;

        let harness = harness_for(app);

        harness.get_by_role_and_label(Role::Status, NOT_UPDATED);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_failed_read_is_tried_again_though_the_vault_did_not_change() {
        for screen in [
            Screen::Dashboard,
            Screen::Health,
            Screen::Backups,
            Screen::Timeline,
            Screen::Gmail,
            Screen::Photos,
            Screen::Settings,
        ] {
            let (mut app, _, _) = vault_app(screen, "failed-once");
            let root = app.dashboard_root.clone().expect("synthetic root");
            let index = synthetic_index(&root);
            app.load_root(root.clone());
            let mut harness = harness_for(app);
            let settled = |app: &DesktopApp| {
                matches!(app.dashboard, DashboardState::Loaded(_))
                    && app.health.is_some()
                    && app.history.is_some()
                    && app.settings.is_some()
                    && !app.settings_read.pending()
                    && (app.screen != Screen::Timeline || app.timeline.is_some())
                    && (app.screen != Screen::Gmail || app.gmail.is_some())
                    && !app.gmail_read.pending()
                    && (app.screen != Screen::Photos || app.photos.data.is_some())
                    && !app.photos.read.pending()
                    && !app.dashboard_read.pending()
                    && !app.health_read.pending()
                    && !app.history_read.pending()
                    && !app.timeline_read.pending()
            };
            step_until(&mut harness, settled);

            // One read fails while nothing in the vault changes.
            let failure = DashboardError::IndexUnreadable;
            let app = harness.state_mut();
            match screen {
                Screen::Dashboard => app.dashboard_read.start(move || Err(failure)),
                Screen::Health => app.health_read.start(move || Err(failure)),
                Screen::Timeline => app.timeline_read.start(move || Err(failure)),
                Screen::Gmail => app.gmail_read.start(move || Err(failure)),
                Screen::Photos => app.photos.read.start(move || Err(failure)),
                Screen::Backups | Screen::Reports => app.history_read.start(move || Err(failure)),
                Screen::Settings => app.settings_read.start(move || Err(failure)),
                Screen::Restore | Screen::Replica | Screen::DataClone | Screen::Maintenance => {
                    unreachable!("nothing is read")
                }
            }
            let failed = |app: &DesktopApp| match app.screen {
                Screen::Dashboard => app.dashboard_failed,
                Screen::Health => app.health_failed,
                Screen::Timeline => app.timeline_failed,
                Screen::Gmail => app.gmail_failed,
                Screen::Photos => app.photos.failed,
                Screen::Backups | Screen::Reports => app.history_failed,
                Screen::Settings => app.settings_failed,
                Screen::Restore | Screen::Replica | Screen::DataClone | Screen::Maintenance => {
                    unreachable!("nothing is read")
                }
            };
            step_until(&mut harness, failed);
            follow_until(&mut harness, |app| !failed(app) && settled(app));
            harness.step();
            assert!(harness.query_by_label(NOT_UPDATED).is_none());
            drop(index);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn the_database_can_be_replaced_while_the_vault_is_open() {
        let (mut app, _, _) = vault_app(Screen::Dashboard, "replaced");
        let root = app.dashboard_root.clone().expect("synthetic root");
        drop(synthetic_index(&root));
        app.load_root(root.clone());
        let mut harness = harness_for(app);
        let idle = |app: &DesktopApp| {
            matches!(app.dashboard, DashboardState::Loaded(_))
                && app.health.is_some()
                && app.history.is_some()
                && !app.probe.pending()
                && !app.dashboard_read.pending()
                && !app.health_read.pending()
                && !app.history_read.pending()
        };
        step_until(&mut harness, idle);

        // Another index, built elsewhere, takes the place of the open one.
        let restored = root.join("restored");
        let index = synthetic_index(&restored);
        import_photo(&root, &index, "restored.jpg");
        drop(index);
        std::fs::rename(
            restored.join("db/localvault.sqlite"),
            root.join("db/localvault.sqlite"),
        )
        .expect("replace the database of an open vault");

        follow_until(&mut harness, |app| {
            matches!(&app.dashboard, DashboardState::Loaded(data)
                if data.recent_files.iter().any(|file| file.name == "restored.jpg"))
        });

        // And one that disappears, as with a disk unplugged, is not passed off as current.
        step_until(&mut harness, idle);
        std::fs::remove_file(root.join("db/localvault.sqlite")).expect("remove the database");
        follow_until(&mut harness, |app| app.dashboard_failed);
        harness.step();
        harness.get_by_role_and_label(Role::Status, NOT_UPDATED);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_slow_disk_never_holds_a_frame() {
        const SLOW: Duration = Duration::from_secs(3);
        let quick = |started: Instant, what: &str| {
            assert!(started.elapsed() < SLOW / 2, "{what} waited for the disk");
        };

        // Opening, refreshing and looking for changes while the index does not answer.
        let (mut app, _, _) = vault_app(Screen::Timeline, "slow-index");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let index = synthetic_index(&root);
        let stalled = app.watch.stall(SLOW);
        let started = Instant::now();
        app.load_root(root.clone());
        let mut harness = harness_for(app);
        harness.state_mut().followed_at = Instant::now() - FOLLOW_INTERVAL;
        harness.step();
        harness.step();
        quick(started, "a frame");
        stalled.join().expect("end the stall");
        drop(index);

        // Looking for the command line, then starting it.
        let (mut app, _, _) = vault_app(Screen::Backups, "slow-start");
        app.program = || {
            std::thread::sleep(SLOW);
            Some(PathBuf::from("synthetic-localvault"))
        };
        app.launcher = Arc::new(|_, _, _| {
            std::thread::sleep(SLOW);
            Err(std::io::Error::other("lento"))
        });
        let other = app.dashboard_root.clone().expect("synthetic root");
        let mut harness = harness_for(app);
        let started = Instant::now();
        harness
            .get_by_role_and_label(Role::Button, "Somente Gmail")
            .click();
        harness.step();
        harness.step();
        quick(started, "choosing a routine");
        step_until(&mut harness, |app| app.request.is_some());
        harness.step();
        let started = Instant::now();
        harness
            .get_by_role_and_label(Role::Button, "Iniciar")
            .click();
        harness.step();
        harness.step();
        quick(started, "confirming");
        harness.get_by_role_and_label(Role::Status, "Iniciando: Somente Gmail…");
        step_until(&mut harness, |app| app.starting.is_none());
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(other);
    }

    #[test]
    fn a_slow_disk_never_holds_the_settings_or_health_screens() {
        const SLOW: Duration = Duration::from_secs(3);
        for screen in [Screen::Settings, Screen::Health] {
            // A folder each: the first one stays open while its app reads.
            let (mut app, _, _) = vault_app(screen, &format!("slow-{screen:?}"));
            let root = app.dashboard_root.clone().expect("synthetic root");
            let index = synthetic_index(&root);
            let stalled = app.watch.stall(SLOW);
            let started = Instant::now();
            app.load_root(root.clone());
            let mut harness = harness_for(app);
            harness.state_mut().followed_at = Instant::now() - FOLLOW_INTERVAL;
            harness.step();
            harness.get_by_role_and_label(Role::Button, "Saúde").click();
            harness.step();
            harness.step();
            assert!(started.elapsed() < SLOW / 2, "a frame waited for the disk");
            stalled.join().expect("end the stall");
            drop(index);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn opening_health_never_waits_for_a_slow_disk() {
        const SLOW: Duration = Duration::from_secs(3);
        let (app, _, _) = vault_app(Screen::Dashboard, "slow-reopen");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let stalled = app.watch.stall(SLOW);
        let mut harness = harness_for(app);
        let started = Instant::now();

        harness.get_by_role_and_label(Role::Button, "Saúde").click();
        harness.step();
        harness.step();

        assert!(started.elapsed() < SLOW / 2, "a frame waited for the disk");
        stalled.join().expect("end the stall");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_program_inside_the_opened_vault_is_never_offered() {
        let (mut app, launches, _) = vault_app(Screen::Backups, "planted");
        app.program = installed_program;
        let root = app.dashboard_root.clone().expect("synthetic root");
        for planted in [".venv/Scripts/localvault.exe", ".venv/bin/localvault"] {
            let planted = root.join(planted);
            std::fs::create_dir_all(planted.parent().expect("parent")).expect("synthetic venv");
            std::fs::write(planted, "").expect("synthetic program");
        }
        let mut harness = harness_for(app);

        press(&mut harness, "Somente Gmail");

        let offered = harness.state().request.as_ref();
        assert!(
            offered.is_none_or(|request| !request.program.starts_with(&root)),
            "the vault's own program was offered"
        );
        assert!(launches.lock().expect("launches").is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_missing_command_line_is_said_instead_of_asking() {
        let (mut app, launches, _) = vault_app(Screen::Backups, "no-program");
        app.program = || None;
        let mut harness = harness_for(app);

        press(&mut harness, "Somente Gmail");

        harness.get_by_role_and_label(Role::Status, NO_PROGRAM);
        assert!(harness.state().request.is_none());
        assert!(launches.lock().expect("launches").is_empty());
    }

    #[test]
    fn a_program_that_cannot_start_is_reported() {
        let (mut app, _, _) = vault_app(Screen::Dashboard, "failure");
        app.launcher = Arc::new(|_, _, _| Err(std::io::Error::other("sem programa")));
        let mut harness = harness_for(app);

        press(&mut harness, "Somente Gmail");
        press(&mut harness, "Iniciar");

        harness.get_by_role_and_label(
            Role::Status,
            "Não foi possível iniciar Somente Gmail: sem programa. Confira a instalação da linha \
             de comando do L-Vault.",
        );
    }

    #[test]
    fn the_dashboard_offers_the_three_web_backups_only_for_a_loaded_vault() {
        let (app, _, _) = vault_app(Screen::Dashboard, "dashboard");
        let harness = harness_for(app);
        for choice in BackupChoice::DASHBOARD {
            harness.get_by_role_and_label(Role::Button, choice.label());
        }
        assert!(harness.query_by_label("Verificar cofre").is_none());

        for dashboard in [DashboardState::Unavailable, DashboardState::NotLoaded] {
            let (mut app, _, _) = vault_app(Screen::Dashboard, "unloaded");
            app.dashboard = dashboard;
            let harness = harness_for(app);
            assert!(harness.query_by_label("Somente Gmail").is_none());
        }
    }

    #[test]
    fn a_backup_can_be_chosen_and_confirmed_from_the_keyboard() {
        let (app, launches, _) = vault_app(Screen::Backups, "keyboard");
        let mut harness = harness_for(app);

        // Twelve navigation buttons, refresh, open, create and then the first routine.
        for _ in 0..16 {
            harness.key_press(egui::Key::Tab);
            harness.step();
        }
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Importar Takeout/Fotos")
                .is_focused()
        );
        harness.key_press(egui::Key::Space);
        harness.step();
        settle(&mut harness);
        harness.key_press(egui::Key::Tab);
        harness.step();
        harness.key_press(egui::Key::Space);
        harness.step();
        settle(&mut harness);

        assert_eq!(launches.lock().expect("launches").len(), 1);
        assert_eq!(
            launches.lock().expect("launches")[0].1,
            BackupChoice::PhotosTakeout
        );
    }

    fn synthetic_settings() -> SettingsData {
        let folder = |path: &str, state| Folder {
            path: path.to_owned(),
            state,
        };
        SettingsData {
            password_configured: Some(true),
            config: Some(ConfigData {
                host: "127.0.0.1".to_owned(),
                port: 8787,
                tls_enabled: false,
                allow_lan: false,
                tls_certfile: String::new(),
                tls_keyfile: String::new(),
                null_text_fields: Default::default(),
                gmail_api_enabled: true,
                gmail_credentials_file: "C:/synthetic-vault/config/google_oauth_client_secret.json"
                    .to_owned(),
                gmail_token_file: "C:/synthetic-vault/config/gmail_token.json".to_owned(),
                source_sync_enabled: true,
                text_index_enabled: false,
                sources: vec![folder("C:/synthetic/Downloads", FolderState::Found)],
                more_sources: 0,
                more_tasks: 0,
                tasks: vec![crate::settings::Task {
                    key: "daily_backup".to_owned(),
                    enabled: true,
                    name: "Daily Backup".to_owned(),
                    frequency: "daily".to_owned(),
                    time: "02:00".to_owned(),
                    days: Vec::new(),
                }],
            }),
            inbox: folder(
                "C:/synthetic-vault/inbox/google_takeout",
                FolderState::Missing,
            ),
        }
    }

    fn synthetic_editor_settings() -> SettingsData {
        let mut settings = synthetic_settings();
        let config = settings.config.as_mut().expect("synthetic config");
        config.tasks.extend([
            crate::settings::Task {
                key: "weekly_takeout".to_owned(),
                enabled: true,
                name: "Weekly Takeout Import".to_owned(),
                frequency: "weekly".to_owned(),
                time: "03:00".to_owned(),
                days: vec!["Sunday".to_owned()],
            },
            crate::settings::Task {
                key: "disk_clone".to_owned(),
                enabled: false,
                name: "Legacy Bootable Disk Clone".to_owned(),
                frequency: "daily".to_owned(),
                time: "03:00".to_owned(),
                days: Vec::new(),
            },
        ]);
        settings
    }

    fn settings_app(settings: SettingsData) -> DesktopApp {
        DesktopApp {
            screen: Screen::Settings,
            dashboard_root: Some(PathBuf::from("C:/synthetic-vault")),
            settings: Some(settings),
            ..DesktopApp::default()
        }
    }

    const INBOX_ROW: &str =
        "Inbox Google Takeout: C:/synthetic-vault/inbox/google_takeout. Ausente";

    #[test]
    fn settings_screen_shows_values_without_explanatory_notes() {
        let harness = harness_for(settings_app(synthetic_settings()));

        for row in [
            "Senha: Configurado",
            "Rede: 127.0.0.1:8787",
            "Certificado TLS: Não configurado",
            "Chave TLS: Não configurado",
            "Fonte 1: C:/synthetic/Downloads. Encontrada",
            "Indexação de texto: Desativada",
            "Daily Backup: daily às 02:00",
            INBOX_ROW,
        ] {
            harness.get_by_role_and_label(Role::Label, row);
        }
        assert!(harness.query_by_label("A senha nunca é exibida.").is_none());
        assert!(
            harness
                .query_by_label("Edite fontes, caminhos, credenciais e preferências do cofre.")
                .is_none()
        );
    }

    #[test]
    fn settings_editor_exposes_named_configuration_and_password_fields() {
        let mut harness = Harness::builder()
            .with_size(egui::vec2(1280.0, 1400.0))
            .build_ui_state(
                |ui, app: &mut DesktopApp| app.ui(ui),
                settings_app(synthetic_editor_settings()),
            );

        press(&mut harness, "Editar configuração");
        for label in [
            "Endereço do painel",
            "Porta",
            "Arquivo de credenciais Gmail",
            "Arquivo de token Gmail",
            "Fonte 1",
        ] {
            harness.get_by_role_and_label(Role::TextInput, label);
        }
        harness.get_by_label("Habilitar Daily Backup");
        harness.get_by_label("Habilitar Legacy Bootable Disk Clone");
        harness.get_by_label("Indexar textos para busca");
        harness.get_by_role_and_label(Role::TextInput, "Dias da semana: Weekly Takeout Import");

        press(&mut harness, "Alterar senha");
        harness.get_by_role_and_label(Role::PasswordInput, "Nova senha");
        harness.get_by_role_and_label(Role::PasswordInput, "Confirmar senha");

        press(&mut harness, "Cancelar senha");
        press(&mut harness, "Editar configuração");
        harness.get_by_role_and_label(Role::Button, "Configurar OAuth do Gmail");
    }

    #[test]
    fn settings_editor_keeps_weekly_days_text_while_typing() {
        let mut harness = Harness::builder()
            .with_size(egui::vec2(1280.0, 1400.0))
            .build_ui_state(
                |ui, app: &mut DesktopApp| app.ui(ui),
                settings_app(synthetic_editor_settings()),
            );

        press(&mut harness, "Editar configuração");
        let label = "Dias da semana: Weekly Takeout Import";
        harness
            .get_by_role_and_label(Role::TextInput, label)
            .focus();
        harness.step();
        harness.key_press(egui::Key::End);
        harness.step();
        harness
            .get_by_role_and_label(Role::TextInput, label)
            .type_text(",");
        harness.step();
        harness.step();
        assert_eq!(
            harness
                .get_by_role_and_label(Role::TextInput, label)
                .value(),
            Some("Sunday,".to_owned())
        );

        harness
            .get_by_role_and_label(Role::TextInput, label)
            .type_text(" Monday");
        harness.step();
        harness.step();
        assert_eq!(
            harness
                .get_by_role_and_label(Role::TextInput, label)
                .value(),
            Some("Sunday, Monday".to_owned())
        );
    }

    #[test]
    fn settings_editor_path_buttons_fit_at_supported_widths() {
        for width in [900.0_f32, 1280.0] {
            let mut harness = Harness::builder()
                .with_size(egui::vec2(width, 1400.0))
                .build_ui_state(
                    |ui, app: &mut DesktopApp| app.ui(ui),
                    settings_app(synthetic_editor_settings()),
                );
            press(&mut harness, "Editar configuração");

            let right_edge = width - 8.0;
            let file_buttons: Vec<_> = harness
                .get_all_by_role_and_label(Role::Button, "Selecionar arquivo")
                .collect();
            assert_eq!(file_buttons.len(), 4);
            for button in file_buttons {
                assert!(
                    button.rect().right() <= right_edge,
                    "file button exceeds the {width}px window: {:?}",
                    button.rect()
                );
            }
            for label in ["Selecionar pasta", "Remover"] {
                let buttons: Vec<_> = harness
                    .get_all_by_role_and_label(Role::Button, label)
                    .collect();
                assert_eq!(buttons.len(), 1, "expected one {label} button");
                for button in buttons {
                    assert!(
                        button.rect().right() <= right_edge,
                        "{label} exceeds the {width}px window: {:?}",
                        button.rect()
                    );
                }
            }
        }
    }

    #[test]
    fn an_unreadable_configuration_shows_no_default_in_its_place() {
        let mut settings = synthetic_settings();
        settings.config = None;
        let harness = harness_for(settings_app(settings));

        harness.get_by_role_and_label(Role::Heading, "Arquivo de configuração não lido");
        assert!(harness.query_by_label_contains("127.0.0.1").is_none());
    }

    #[test]
    fn a_long_source_path_is_offered_in_full() {
        let mut settings = synthetic_settings();
        let path = format!("C:/{}fim", "pasta/".repeat(100));
        settings.config.as_mut().expect("config").sources[0].path = path;
        let harness = harness_for(settings_app(settings));

        harness.get_by_label("Texto completo de fonte 1");
    }

    #[test]
    fn a_cut_source_is_never_offered_as_the_full_value() {
        let mut settings = synthetic_settings();
        let path = format!("C:/{}…", "a".repeat(TEXT_LIMIT));
        settings.config.as_mut().expect("config").sources[0].path = path.clone();
        let mut harness = harness_for(settings_app(settings));

        let spoken = format!("Fonte 1: {}. Encontrada{CUT_TEXT}", excerpt(&path));
        harness.get_by_role_and_label(Role::Label, &spoken);
        assert!(
            harness
                .query_by_label("Texto completo de fonte 1")
                .is_none()
        );
        // Focus scrolls the header into the window, where Enter opens it.
        harness
            .get_by_label("Início do texto cortado de fonte 1")
            .focus();
        harness.run();
        harness.key_press(egui::Key::Enter);
        harness.run();
        harness.get_by_label("Copiar só o início de fonte 1");
    }

    #[test]
    fn keyboard_focus_scrolls_the_settings_to_the_last_row() {
        let mut harness = Harness::builder()
            .with_size(egui::vec2(900.0, 620.0))
            .build_ui_state(
                |ui, app: &mut DesktopApp| app.ui(ui),
                settings_app(synthetic_settings()),
            );

        for _ in 0..65 {
            harness.key_press(egui::Key::Tab);
            harness.run();
            if harness
                .get_by_role_and_label(Role::Label, INBOX_ROW)
                .is_focused()
            {
                break;
            }
        }

        let row = harness.get_by_role_and_label(Role::Label, INBOX_ROW);
        assert!(row.is_focused(), "the last row should be reachable by Tab");
        assert!(row.rect().bottom() <= 620.0, "{:?}", row.rect());
    }

    #[test]
    fn opening_a_vault_reads_its_settings() {
        let mut app = settings_app(synthetic_settings());
        app.load_root_with(
            PathBuf::from("C:/synthetic-missing-vault"),
            |_| Ok(DashboardData::default()),
            |_| Ok(synthetic_health()),
        );
        assert!(app.settings.is_none(), "another vault's settings must go");
        let mut harness = Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        step_until(&mut harness, |app| !app.settings_read.pending());
        harness.step();

        harness.get_by_role_and_label(Role::Heading, "Configuração indisponível");
    }

    #[test]
    fn settings_oauth_form_requires_valid_values_and_keeps_the_secret_out_of_the_arguments() {
        let calls: Arc<Mutex<Vec<(PathBuf, PathBuf, crate::oauth::OAuthDraft)>>> = Arc::default();
        let seen = calls.clone();
        let mut app = settings_app(synthetic_editor_settings());
        app.program = || Some(PathBuf::from("synthetic-localvault"));
        app.settings_editor.oauth_runner = Arc::new(move |program, root, draft| {
            seen.lock()
                .expect("calls")
                .push((program.to_owned(), root.to_owned(), draft.clone()));
            Ok::<(), String>(())
        });
        let mut harness = Harness::builder()
            .with_size(egui::vec2(1280.0, 1000.0))
            .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        press(&mut harness, "Configurar OAuth do Gmail");
        harness.get_by_role_and_label(Role::TextInput, "Client ID do Gmail");
        harness.get_by_role_and_label(Role::PasswordInput, "Client Secret do Gmail");
        assert!(disabled(&harness, "Salvar credenciais OAuth"));

        harness.state_mut().settings_editor.oauth = crate::oauth::OAuthDraft {
            client_id: "synthetic-client.apps.googleusercontent.com".to_owned(),
            client_secret: "GOCSPX-synthetic-client-secret".to_owned(),
            project_id: "synthetic-project".to_owned(),
        };
        harness.step();
        harness.get_by_role_and_label(Role::Button, "Salvar credenciais OAuth");

        press(&mut harness, "Salvar credenciais OAuth");
        step_until(&mut harness, |app| {
            !app.settings_editor.oauth_save.pending()
        });
        harness.step();

        let calls = calls.lock().expect("calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, PathBuf::from("synthetic-localvault"));
        assert_eq!(
            calls[0].2.client_id,
            "synthetic-client.apps.googleusercontent.com"
        );
        assert_eq!(calls[0].2.client_secret, "GOCSPX-synthetic-client-secret");
        drop(calls);
        assert!(
            harness
                .query_by_label("Credenciais OAuth do Gmail salvas.")
                .is_none()
        );
        assert!(
            harness
                .state()
                .settings_editor
                .oauth
                .client_secret
                .is_empty()
        );
    }

    #[test]
    fn settings_oauth_is_closed_while_configuration_is_being_edited() {
        let mut app = settings_app(synthetic_editor_settings());
        app.program = || Some(PathBuf::from("synthetic-localvault"));
        let mut harness = Harness::builder()
            .with_size(egui::vec2(1280.0, 1400.0))
            .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        press(&mut harness, "Editar configuração");
        assert!(disabled(&harness, "Configurar OAuth do Gmail"));

        press(&mut harness, "Cancelar edição");
        assert!(!disabled(&harness, "Configurar OAuth do Gmail"));

        press(&mut harness, "Configurar OAuth do Gmail");
        harness.state_mut().settings_editor.oauth = crate::oauth::OAuthDraft {
            client_id: "synthetic-client.apps.googleusercontent.com".to_owned(),
            client_secret: "GOCSPX-synthetic-client-secret".to_owned(),
            project_id: String::new(),
        };
        harness.step();
        press(&mut harness, "Editar configuração");
        assert!(
            harness
                .state()
                .settings_editor
                .oauth
                .client_secret
                .is_empty()
        );
    }

    #[test]
    fn settings_draft_survives_leaving_the_screen_and_secrets_are_dropped() {
        let mut app = settings_app(synthetic_editor_settings());
        let mut harness = Harness::builder()
            .with_size(egui::vec2(1280.0, 1400.0))
            .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        press(&mut harness, "Editar configuração");
        let label = "Endereço do painel";
        harness
            .get_by_role_and_label(Role::TextInput, label)
            .focus();
        harness.step();
        harness.key_press(egui::Key::End);
        harness.step();
        harness
            .get_by_role_and_label(Role::TextInput, label)
            .type_text("x");
        harness.step();
        harness.step();
        press(&mut harness, "Dashboard");
        press(&mut harness, "Configuração");

        assert_eq!(
            harness
                .get_by_role_and_label(Role::TextInput, label)
                .value(),
            Some("127.0.0.1x".to_owned())
        );

        press(&mut harness, "Alterar senha");
        harness
            .get_by_role_and_label(Role::PasswordInput, "Nova senha")
            .type_text("GOCSPX-secret-must-not-remain");
        harness.step();
        press(&mut harness, "Dashboard");
        press(&mut harness, "Configuração");
        assert!(
            harness
                .query_by_role_and_label(Role::PasswordInput, "Nova senha")
                .is_none()
        );
        assert!(harness.state().settings_editor.password.is_empty());
    }

    #[test]
    fn settings_oauth_form_reports_a_failed_save_without_echoing_the_secret() {
        let mut app = settings_app(synthetic_editor_settings());
        app.program = || Some(PathBuf::from("synthetic-localvault"));
        app.settings_editor.oauth_runner = Arc::new(|_, _, _| {
            Err("synthetic failure containing GOCSPX-secret-must-not-appear".to_owned())
        });
        let mut harness = Harness::builder()
            .with_size(egui::vec2(1280.0, 1000.0))
            .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        press(&mut harness, "Configurar OAuth do Gmail");
        harness.state_mut().settings_editor.oauth = crate::oauth::OAuthDraft {
            client_id: "synthetic-client.apps.googleusercontent.com".to_owned(),
            client_secret: "GOCSPX-synthetic-client-secret".to_owned(),
            project_id: String::new(),
        };
        harness.step();
        press(&mut harness, "Salvar credenciais OAuth");
        step_until(&mut harness, |app| {
            !app.settings_editor.oauth_save.pending()
        });
        harness.step();

        harness.get_by_role_and_label(
            Role::Status,
            "Não foi possível salvar as credenciais OAuth do Gmail.",
        );
        assert!(
            harness
                .query_by_label_contains("GOCSPX-secret-must-not-appear")
                .is_none()
        );
        assert!(
            harness
                .state()
                .settings_editor
                .oauth
                .client_secret
                .is_empty()
        );
    }

    #[test]
    fn settings_oauth_form_lets_the_unknown_runner_program_fail_with_a_message() {
        let mut app = settings_app(synthetic_editor_settings());
        app.program = || None;
        let mut harness = Harness::builder()
            .with_size(egui::vec2(1280.0, 1000.0))
            .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);

        press(&mut harness, "Configurar OAuth do Gmail");
        harness.state_mut().settings_editor.oauth = crate::oauth::OAuthDraft {
            client_id: "synthetic-client.apps.googleusercontent.com".to_owned(),
            client_secret: "GOCSPX-synthetic-client-secret".to_owned(),
            project_id: String::new(),
        };
        harness.step();
        press(&mut harness, "Salvar credenciais OAuth");
        step_until(&mut harness, |app| {
            !app.settings_editor.oauth_save.pending()
        });
        harness.step();

        harness.get_by_role_and_label(
            Role::Status,
            "Não foi possível salvar as credenciais OAuth do Gmail.",
        );
    }

    #[test]
    fn settings_oauth_has_a_1280_pixel_render_in_dark_and_light_at_both_supported_sizes() {
        for (theme, shade) in [(egui::Theme::Dark, "dark"), (egui::Theme::Light, "light")] {
            for (width, height) in [(1280_u16, 800_u16), (900, 620)] {
                let mut app = settings_app(synthetic_editor_settings());
                app.program = || Some(PathBuf::from("synthetic-localvault"));
                app.settings_editor.oauth_runner = Arc::new(|_, _, _| Ok::<(), String>(()));
                let mut harness = Harness::builder()
                    .with_size(egui::vec2(f32::from(width), f32::from(height)))
                    .with_theme(theme)
                    .build_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app);
                press(&mut harness, "Configurar OAuth do Gmail");
                harness.state_mut().settings_editor.oauth = crate::oauth::OAuthDraft {
                    client_id: "synthetic-client.apps.googleusercontent.com".to_owned(),
                    client_secret: "GOCSPX-synthetic-client-secret".to_owned(),
                    project_id: "synthetic-project".to_owned(),
                };
                harness.step();
                let image = harness.render().expect("render settings oauth form");
                assert_eq!(image.dimensions(), (width.into(), height.into()));
                let name = format!("settings-oauth-{shade}-{width}x{height}.png");
                if let Some(path) = evidence_path(&name) {
                    image
                        .save(path)
                        .expect("save settings oauth screenshot evidence");
                }
            }
        }
    }

    #[test]
    fn settings_screen_has_a_1280_pixel_render() {
        for (theme, shade) in [(egui::Theme::Dark, "dark"), (egui::Theme::Light, "light")] {
            for (width, height) in [(1280_u16, 800_u16), (900, 620)] {
                let app = settings_app(synthetic_settings());
                let name = format!("settings-{shade}-{width}x{height}.png");
                render_evidence(app, theme, (width, height), 0, &name);
            }
        }
    }

    #[test]
    fn settings_editor_has_a_1280_pixel_render_in_dark_and_light_at_both_supported_sizes() {
        for (theme, shade) in [(egui::Theme::Dark, "dark"), (egui::Theme::Light, "light")] {
            for (width, height) in [(1280_u16, 800_u16), (900, 620)] {
                let mut harness = Harness::builder()
                    .with_size(egui::vec2(f32::from(width), f32::from(height)))
                    .with_theme(theme)
                    .build_ui_state(
                        |ui, app: &mut DesktopApp| {
                            egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                        },
                        settings_app(synthetic_editor_settings()),
                    );
                press(&mut harness, "Editar configuração");
                let image = harness.render().expect("render settings editor");
                assert_eq!(image.dimensions(), (width.into(), height.into()));
                let name = format!("settings-editor-{shade}-{width}x{height}.png");
                if let Some(path) = evidence_path(&name) {
                    image
                        .save(path)
                        .expect("save settings editor screenshot evidence");
                }
            }
        }
    }

    #[test]
    fn health_origins_has_a_1280_pixel_render() {
        for (width, height) in [(1280_u16, 800_u16), (900, 620)] {
            // Tab to the indexed origin, which scrolls it into view.
            let mut app = health_app();
            app.health.as_mut().expect("synthetic health").sources.push(
                crate::health::SourceTotal {
                    source: "gmail_api".to_owned(),
                    files: 6,
                    bytes: 1_048_576,
                },
            );
            let name = format!("health-sources-dark-{width}x{height}.png");
            render_evidence(app, egui::Theme::Dark, (width, height), 24, &name);
        }
    }

    fn render_evidence(
        app: DesktopApp,
        theme: egui::Theme,
        (width, height): (u16, u16),
        tabs: usize,
        name: &str,
    ) {
        let mut harness = Harness::builder()
            .with_size(egui::vec2(f32::from(width), f32::from(height)))
            .with_theme(theme)
            .build_ui_state(
                |ui, app: &mut DesktopApp| {
                    egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                },
                app,
            );
        // Initial background reads may need several frames before a static screen is ready.
        harness.run_steps(9);
        for _ in 0..tabs {
            harness.key_press(egui::Key::Tab);
            harness.run();
        }
        let image = harness.render().expect("render a screen");
        assert_eq!(image.dimensions(), (width.into(), height.into()));
        if let Some(path) = evidence_path(name) {
            image.save(path).expect("save desktop screenshot evidence");
        }
    }

    #[test]
    fn each_backup_state_has_a_1280_pixel_render_and_one_at_the_minimum_window() {
        let root = PathBuf::from("C:/synthetic-vault/a-folder-with-a-long-name/another-one/cofre");
        for (screen, width, height) in [
            (Screen::Dashboard, 1280_u16, 800_u16),
            (Screen::Dashboard, 900, 620),
            (Screen::Backups, 1280, 800),
            (Screen::Backups, 900, 620),
        ] {
            for (state, theme) in ["idle", "confirm", "running", "failed"]
                .into_iter()
                .flat_map(|state| [(state, egui::Theme::Dark), (state, egui::Theme::Light)])
            {
                let (_sender, done) = mpsc::channel();
                let mut app = DesktopApp {
                    screen,
                    history: Some(synthetic_history(3)),
                    dashboard_root: Some(root.clone()),
                    dashboard: DashboardState::Loaded(DashboardData {
                        recent_files: (0..8)
                            .map(|index| crate::dashboard::DashboardFile {
                                name: format!("synthetic-photo-{index:02}.jpg"),
                                stored_path: root
                                    .join("vault")
                                    .join(format!("synthetic-photo-{index:02}.jpg"))
                                    .to_string_lossy()
                                    .into_owned(),
                                file: root
                                    .join("vault")
                                    .join(format!("synthetic-photo-{index:02}.jpg")),
                                source: "Fotos".to_owned(),
                                media_type: "photo".to_owned(),
                                size_bytes: 4096,
                                exists: true,
                            })
                            .collect(),
                        ..DashboardData::default()
                    }),
                    ..DesktopApp::default()
                };
                let choice = BackupChoice::Everything;
                let expected = match state {
                    "confirm" => {
                        app.request = Some(Request {
                            choice,
                            root: root.clone(),
                            program: PathBuf::from("C:/synthetic-app/.venv/Scripts/localvault.exe"),
                            focus: true,
                        });
                        "Iniciar".to_owned()
                    }
                    "running" => {
                        app.running = Some(Running {
                            choice,
                            root: root.clone(),
                            done,
                        });
                        format!(
                            "Em execução: {}. Fechar a janela não interrompe.",
                            choice.label()
                        )
                    }
                    "failed" => {
                        let notice = format!(
                            "{} terminou com erro (código 1). Veja o registro na pasta logs.",
                            choice.label()
                        );
                        app.notice = Some((root.clone(), notice.clone()));
                        notice
                    }
                    _ => choice.label().to_owned(),
                };
                let size = egui::vec2(f32::from(width), f32::from(height));
                let mut harness = Harness::builder()
                    .with_size(size)
                    .with_theme(theme)
                    .build_ui_state(
                        |ui, app: &mut DesktopApp| {
                            egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                        },
                        app,
                    );
                harness.run_steps(4);

                let shown = harness.get_by_label(&expected).rect();
                assert!(
                    shown.right() <= size.x && shown.bottom() <= size.y,
                    "{state} is cut off at {width}x{height}: {shown:?}"
                );
                let image = harness.render().expect("render a backup state");
                assert_eq!(image.dimensions(), (width.into(), height.into()));
                let prefix = if screen == Screen::Backups {
                    "backups"
                } else {
                    "backup"
                };
                let shade = if theme == egui::Theme::Dark {
                    "dark"
                } else {
                    "light"
                };
                let name = format!("{prefix}-{state}-{shade}-{width}x{height}.png");
                if let Some(path) = evidence_path(&name) {
                    image.save(path).expect("save desktop screenshot evidence");
                }
            }
        }
    }

    #[test]
    fn a_failed_health_read_is_tried_again_without_the_user() {
        let (mut app, _, _) = vault_app(Screen::Health, "health-retry");
        let root = app.dashboard_root.clone().expect("synthetic root");
        app.load_root(root.clone());
        let mut harness = harness_for(app);
        step_until(&mut harness, |app| app.health_failed);
        harness.step();
        harness.get_by_role_and_label(Role::Heading, "Saúde do cofre indisponível");

        std::fs::create_dir_all(root.join("db")).expect("synthetic index folder");
        let index = rusqlite::Connection::open(root.join("db/localvault.sqlite"))
            .expect("create synthetic index");
        index
            .execute_batch(
                "BEGIN;
                 CREATE TABLE files (id INTEGER PRIMARY KEY, path TEXT, size INTEGER, source TEXT);
                 CREATE TABLE backup_runs (
                     id INTEGER PRIMARY KEY, source TEXT, mode TEXT, status TEXT,
                     started_at TEXT, finished_at TEXT
                 );
                 CREATE TABLE import_errors (id INTEGER PRIMARY KEY, created_at TEXT);
                 CREATE TABLE duplicate_groups (id INTEGER PRIMARY KEY, total_size INTEGER);
                 CREATE TABLE duplicate_files (group_id INTEGER, file_id INTEGER);
                 COMMIT;",
            )
            .expect("create synthetic schema");
        harness.state_mut().followed_at = Instant::now() - FOLLOW_INTERVAL;
        harness.step();
        assert!(!disabled(&harness, "Atualizar"));
        step_until(&mut harness, |app| app.health.is_some());
        drop(index);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_configuration_refused_for_a_moment_is_read_again() {
        let (mut app, _, _) = vault_app(Screen::Settings, "settings-retry");
        let root = app.dashboard_root.clone().expect("synthetic root");
        let config = root.join("config/config.yaml");
        std::fs::create_dir_all(&config).expect("something that cannot be read as the file");
        app.load_root(root.clone());
        let mut harness = harness_for(app);
        step_until(&mut harness, |app| app.settings_failed);

        std::fs::remove_dir(&config).expect("remove the stand-in");
        std::fs::write(&config, "viewer: {port: 9000}").expect("write synthetic config");
        harness.state_mut().followed_at = Instant::now() - FOLLOW_INTERVAL;
        harness.step();
        // What was read stays on screen while it is read again.
        assert!(
            harness
                .query_by_label("Carregando dados do cofre…")
                .is_none()
        );
        step_until(&mut harness, |app| !app.settings_failed);
        harness.step();
        harness.get_by_role_and_label(Role::Label, "Rede: 127.0.0.1:9000");
        let _ = std::fs::remove_dir_all(root);
    }

    // Where CI asks the render tests to leave their screenshots.
    pub(super) fn evidence_path(name: &str) -> Option<PathBuf> {
        std::env::var_os("LV_DESKTOP_CAPTURE")?;
        let folder =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/desktop-evidence/issue-99");
        std::fs::create_dir_all(&folder).expect("create screenshot evidence folder");
        Some(folder.join(name))
    }

    #[test]
    fn loaded_dashboard_fits_minimum_and_desktop_viewports() {
        for (width, height) in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut app = DesktopApp::default();
            app.dashboard = DashboardState::Loaded(DashboardData {
                stats: crate::dashboard::DashboardStats {
                    emails: 3,
                    attachments: 2,
                    photos: 4,
                    videos: 1,
                    storage_bytes: 1_073_741_824,
                    missing_files: 1,
                },
                recent_files: (0..8)
                    .map(|index| crate::dashboard::DashboardFile {
                        name: format!("synthetic-photo-archive-item-{index:02}.jpg"),
                        stored_path: format!(
                            "C:/synthetic-vault/vault/photos/synthetic-photo-archive-item-{index:02}.jpg"
                        ),
                        file: PathBuf::from(format!(
                            "C:/synthetic-vault/vault/photos/synthetic-photo-archive-item-{index:02}.jpg"
                        )),
                        source: "Fotos".to_owned(),
                        media_type: "photo".to_owned(),
                        size_bytes: 4096,
                        exists: true,
                    })
                    .collect(),
            });
            let _harness = Harness::builder()
                .with_size(egui::vec2(width, height))
                .build_ui_state(
                    |ui, app: &mut DesktopApp| {
                        let viewport_right = ui.max_rect().right();
                        egui::Frame::central_panel(ui.style()).show(ui, |ui| {
                            app.ui(ui);
                            let content_right = ui.min_rect().right();
                            assert!(
                                content_right <= viewport_right,
                                "loaded dashboard exceeds the {width}x{height}px viewport: right={content_right}, viewport={viewport_right}"
                            );
                        });
                    },
                    app,
                );
        }
    }

    #[test]
    fn data_clone_is_reachable_from_navigation() {
        let mut harness = harness_for(DesktopApp::default());

        harness.get_by_role_and_label(Role::Button, "Clone de dados");
    }
}
