use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui::{self, WidgetInfo, accesskit::Role};

use crate::dashboard::{DashboardData, DashboardError, read_dashboard};
use crate::health::{HealthData, read_health};

const NAVIGATION_WIDTH: f32 = 224.0;

type VaultRead = (
    Result<DashboardData, DashboardError>,
    Result<HealthData, DashboardError>,
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Screen {
    Dashboard,
    Health,
}

pub struct DesktopApp {
    screen: Screen,
    dashboard_root: Option<PathBuf>,
    dashboard: DashboardState,
    // `None` after a finished read means the health data could not be read.
    health: Option<HealthData>,
    dashboard_receiver: Option<Receiver<VaultRead>>,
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
            dashboard_receiver: None,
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
        self.poll_dashboard(ui.ctx());
        let loading = matches!(self.dashboard, DashboardState::Loading);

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
        match (&self.dashboard, &self.health) {
            (DashboardState::Loading, _) => loading_card(ui),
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
        let (sender, receiver) = mpsc::channel();
        self.dashboard_root = Some(root.clone());
        self.dashboard = DashboardState::Loading;
        self.health = None;
        self.dashboard_receiver = Some(receiver);

        let started = std::thread::Builder::new()
            .name("lvault-dashboard-read".to_owned())
            .spawn(move || {
                let _ = sender.send((read_dashboard(&root), read_health(&root)));
            });
        if started.is_err() {
            self.dashboard_receiver = None;
            self.dashboard = DashboardState::Unavailable;
        }
    }

    fn poll_dashboard(&mut self, context: &egui::Context) {
        let result = self.dashboard_receiver.as_ref().map(Receiver::try_recv);
        match result {
            Some(Ok((dashboard, health))) => {
                self.dashboard_receiver = None;
                self.health = health.ok();
                self.dashboard =
                    dashboard.map_or(DashboardState::Unavailable, DashboardState::Loaded);
            }
            Some(Err(TryRecvError::Disconnected)) => {
                self.dashboard_receiver = None;
                self.dashboard = DashboardState::Unavailable;
            }
            Some(Err(TryRecvError::Empty)) => {
                context.request_repaint_after(Duration::from_millis(100));
            }
            None => {}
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
                focusable_row(ui, &file.name, |ui| {
                    ui.label(format!("{} · {}", file.source, file.media_type));
                    ui.label(format!("{:.2} MiB", file.size_bytes as f64 / 1_048_576.0));
                    ui.label(if file.exists { "No disco" } else { "Ausente" });
                });
            }
        });
}

// A list row whose title takes focus, so the keyboard can walk and scroll the list.
fn focusable_row(ui: &mut egui::Ui, title: &str, details: impl FnOnce(&mut egui::Ui)) {
    let row = egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            let title = ui.add(
                egui::Label::new(egui::RichText::new(title).strong())
                    .sense(egui::Sense::focusable_noninteractive()),
            );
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
                focusable_row(ui, check.name, |ui| {
                    ui.label(if check.ok { "OK" } else { "Atenção" });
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
                ("Execuções interrompidas", health.stale_runs.to_string()),
            ] {
                focusable_row(ui, name, |ui| {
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
                focusable_row(ui, run.label, |ui| {
                    ui.label(format!("{} · {}", run.source, run.mode));
                    ui.label(&run.status);
                    ui.label(&run.started_at);
                });
            }

            ui.add_space(20.0);
            heading(ui, "Ainda não avaliado nesta versão");
            ui.add_space(8.0);
            ui.label("Réplica, ensaio de restauração, agendador do Windows e clone de dados.");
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
        harness.get_by_role_and_label(Role::Label, "Espaço livre");
        harness.get_by_role_and_label(Role::Label, "Verificação completa");
        harness.get_by_role_and_label(Role::Heading, "Ainda não avaliado nesta versão");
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

        let last = harness.get_by_role_and_label(Role::Label, "Última execução");
        assert!(last.is_focused(), "the run row should be reachable by Tab");
        assert!(
            last.rect().bottom() <= 620.0,
            "the focused row should be scrolled into view: {:?}",
            last.rect()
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
