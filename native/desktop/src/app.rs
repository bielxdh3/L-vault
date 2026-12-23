use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui::{self, WidgetInfo, accesskit::Role};

use crate::dashboard::{DashboardData, DashboardError, read_dashboard};
use crate::health::{HealthData, read_health};

const NAVIGATION_WIDTH: f32 = 224.0;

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
}

pub struct DesktopApp {
    screen: Screen,
    dashboard_root: Option<PathBuf>,
    dashboard: DashboardState,
    // `None` with no health read pending means the health data could not be read.
    health: Option<HealthData>,
    // Each read publishes on its own, so a slow one does not hold the other screen back.
    dashboard_read: Reader<DashboardData>,
    health_read: Reader<HealthData>,
    // Set by the open button; the window shell shows the dialog, as only it has the parent handle.
    open_requested: bool,
}

enum DashboardState {
    NotLoaded,
    Loading,
    Loaded(DashboardData),
    Unavailable,
}

impl Default for DesktopApp {
    fn default() -> Self {
        Self {
            screen: Screen::Dashboard,
            dashboard_root: None,
            dashboard: DashboardState::NotLoaded,
            health: None,
            dashboard_read: Reader::new("lvault-dashboard-read"),
            health_read: Reader::new("lvault-health-read"),
            open_requested: false,
        }
    }
}

impl DesktopApp {
    pub fn from_environment() -> Self {
        let mut app = Self::default();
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
        }
    }

    // Title and vault actions shared by both screens.
    fn header(&mut self, ui: &mut egui::Ui, title: &'static str, subtitle: &str) {
        self.poll_reads(ui.ctx());
        // Each screen waits only for the read it shows.
        let loading = match self.screen {
            Screen::Dashboard => matches!(self.dashboard, DashboardState::Loading),
            Screen::Health => self.health_read.pending(),
        };

        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                heading(ui, title);
                ui.add_space(8.0);
                ui.label(subtitle);
            });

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
            });
        });
        ui.add_space(28.0);
    }

    fn health_content(&mut self, ui: &mut egui::Ui) {
        self.header(
            ui,
            "Saúde local",
            "Integridade, recuperação e espaço disponível.",
        );
        if self.health_read.pending() {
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

    fn dashboard_content(&mut self, ui: &mut egui::Ui) {
        self.header(
            ui,
            "Visão geral",
            "Resumo local do cofre e das atividades recentes.",
        );
        match &self.dashboard {
            DashboardState::NotLoaded => {
                message_card(
                    ui,
                    "Nenhum cofre aberto",
                    "Nenhum dado de cofre está carregado.",
                );
            }
            DashboardState::Loading => loading_card(ui),
            DashboardState::Unavailable => message_card(
                ui,
                "Dados do cofre indisponíveis",
                "Não foi possível ler o índice local. Verifique se a pasta selecionada contém um cofre L-Vault acessível.",
            ),
            DashboardState::Loaded(data) => render_dashboard_data(ui, data),
        }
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

    fn reload_dashboard(&mut self) {
        if let Some(root) = self.dashboard_root.clone() {
            self.load_root(root);
        }
    }

    fn load_root(&mut self, root: PathBuf) {
        self.load_root_with(root, read_dashboard, read_health);
    }

    // The tests pass their own reads, to hold one while asking for another.
    fn load_root_with(
        &mut self,
        root: PathBuf,
        read_dashboard: impl FnOnce(&Path) -> Result<DashboardData, DashboardError> + Send + 'static,
        read_health: impl FnOnce(&Path) -> Result<HealthData, DashboardError> + Send + 'static,
    ) {
        self.dashboard_root = Some(root.clone());
        self.health = None;
        let health_root = root.clone();
        self.health_read.start(move || read_health(&health_root));
        self.dashboard_read.start(move || read_dashboard(&root));
        self.dashboard = if self.dashboard_read.pending() {
            DashboardState::Loading
        } else {
            DashboardState::Unavailable
        };
    }

    fn poll_reads(&mut self, context: &egui::Context) {
        if let Some(result) = self.dashboard_read.poll(context) {
            self.dashboard = result.map_or(DashboardState::Unavailable, DashboardState::Loaded);
        }
        if let Some(result) = self.health_read.poll(context) {
            self.health = result.ok();
        }
    }

    fn navigation(&mut self, ui: &mut egui::Ui, height: f32) {
        ui.set_min_size(egui::vec2(NAVIGATION_WIDTH, height));
        ui.add_space(18.0);
        ui.label(egui::RichText::new("L-Vault").size(24.0).strong());
        ui.label("Cofre local");
        ui.add_space(26.0);
        ui.label(egui::RichText::new("ÁREAS").small().strong());
        ui.add_space(8.0);

        if ui
            .add_sized(
                [NAVIGATION_WIDTH - 28.0, 42.0],
                egui::Button::new("Dashboard").selected(self.screen == Screen::Dashboard),
            )
            .clicked()
        {
            self.screen = Screen::Dashboard;
        }

        if ui
            .add_sized(
                [NAVIGATION_WIDTH - 28.0, 42.0],
                egui::Button::new("Saúde").selected(self.screen == Screen::Health),
            )
            .clicked()
        {
            self.screen = Screen::Health;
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

fn render_dashboard_data(ui: &mut egui::Ui, data: &DashboardData) {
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

    ui.add_space(24.0);
    heading(ui, "Arquivos recentes");
    ui.add_space(8.0);
    if data.recent_files.is_empty() {
        ui.label("Nenhum arquivo indexado no cofre.");
        return;
    }

    egui::ScrollArea::vertical()
        .max_height(ui.available_height())
        .show(ui, |ui| {
            for file in &data.recent_files {
                focusable_row(ui, &file.name, &file.name, |ui| {
                    ui.label(format!("{} · {}", file.source, file.media_type));
                    ui.label(format!("{:.2} MiB", file.size_bytes as f64 / 1_048_576.0));
                    ui.label(if file.exists { "No disco" } else { "Ausente" });
                });
            }
        });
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

fn loading_card(ui: &mut egui::Ui) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        let response = ui.label("Carregando dados do cofre…");
        response
            .widget_info(|| WidgetInfo::labeled(Role::Status, true, "Carregando dados do cofre…"));
        ui.spinner();
    });
}

fn render_health(ui: &mut egui::Ui, health: &HealthData) {
    let checks = health.checks();
    let pending = checks.iter().filter(|check| !check.ok).count();
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Replica, restore drill, scheduler and clone are not read yet, so never say "healthy".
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
            heading(ui, "Ainda não avaliado nesta versão");
            ui.add_space(8.0);
            // Focusable, or the keyboard never scrolls down to what is missing from the screen.
            let missing = "Réplica, ensaio de restauração, agendador do Windows e clone de dados.";
            focusable_row(ui, missing, missing, |_| {});
        });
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

#[cfg(test)]
mod tests {
    use eframe::egui::accesskit::Role;
    use egui_kittest::{
        Harness,
        kittest::{NodeT as _, Queryable as _},
    };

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
        app.load_root_with(root.clone(), dashboard_read(1, Some(held)), read_health);
        assert_eq!(starts.recv_timeout(Duration::from_secs(5)), Ok(1));
        app.load_root_with(root, dashboard_read(2, None), read_health);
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

        // Two navigation buttons and the open action come before the 25 rows.
        for _ in 0..28 {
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

        // Two navigation buttons, the open action, six checks, four indicators and one run.
        for _ in 0..14 {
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

        // One stop past the last run, which the test above reaches with 14.
        for _ in 0..15 {
            harness.key_press(egui::Key::Tab);
            harness.run();
        }

        let note = harness.get_by_role_and_label(
            Role::Label,
            "Réplica, ensaio de restauração, agendador do Windows e clone de dados.",
        );
        assert!(note.is_focused(), "the note should be reachable by Tab");
        assert!(
            note.rect().bottom() <= 620.0,
            "the focused note should be scrolled into view: {:?}",
            note.rect()
        );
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

    // Where CI asks the render tests to leave their screenshots.
    fn evidence_path(name: &str) -> Option<PathBuf> {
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
}
