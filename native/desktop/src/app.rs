use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui::{self, WidgetInfo, accesskit::Role};

use crate::dashboard::{DashboardData, DashboardError, read_dashboard};

const NAVIGATION_WIDTH: f32 = 224.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Screen {
    Dashboard,
    Health,
}

pub struct DesktopApp {
    screen: Screen,
    dashboard_root: Option<PathBuf>,
    dashboard: DashboardState,
    dashboard_receiver: Option<Receiver<Result<DashboardData, DashboardError>>>,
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
            dashboard_receiver: None,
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
            Screen::Health => {
                heading(ui, "Saúde local");
                ui.add_space(8.0);
                ui.label("Integridade, recuperação e espaço disponível.");
                ui.add_space(28.0);
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    heading(ui, "Saúde do cofre ainda não está disponível");
                    ui.add_space(6.0);
                    ui.label("Os indicadores de saúde ainda não foram carregados nesta etapa.");
                });
            }
        }
    }

    fn dashboard_content(&mut self, ui: &mut egui::Ui) {
        self.poll_dashboard(ui.ctx());
        let loading = matches!(self.dashboard, DashboardState::Loading);

        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                heading(ui, "Visão geral");
                ui.add_space(8.0);
                ui.label("Resumo local do cofre e das atividades recentes.");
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
                    self.choose_root();
                }
            });
        });

        ui.add_space(28.0);
        match &self.dashboard {
            DashboardState::NotLoaded => {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    heading(ui, "Nenhum cofre aberto");
                    ui.add_space(6.0);
                    ui.label("Nenhum dado de cofre está carregado.");
                });
            }
            DashboardState::Loading => {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let response = ui.label("Carregando dados do cofre…");
                    response.widget_info(|| {
                        WidgetInfo::labeled(Role::Status, true, "Carregando dados do cofre…")
                    });
                    ui.spinner();
                });
            }
            DashboardState::Unavailable => {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    heading(ui, "Dados do cofre indisponíveis");
                    ui.add_space(6.0);
                    ui.label(
                        "Não foi possível ler o índice local. Verifique se a pasta selecionada contém um cofre L-Vault acessível.",
                    );
                });
            }
            DashboardState::Loaded(data) => render_dashboard_data(ui, data),
        }
    }

    fn choose_root(&mut self) {
        if let Some(root) = rfd::FileDialog::new()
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
        self.dashboard_receiver = Some(receiver);

        let started = std::thread::Builder::new()
            .name("lvault-dashboard-read".to_owned())
            .spawn(move || {
                let _ = sender.send(read_dashboard(&root));
            });
        if started.is_err() {
            self.dashboard_receiver = None;
            self.dashboard = DashboardState::Unavailable;
        }
    }

    fn poll_dashboard(&mut self, context: &egui::Context) {
        let result = self.dashboard_receiver.as_ref().map(Receiver::try_recv);
        match result {
            Some(Ok(Ok(data))) => {
                self.dashboard_receiver = None;
                self.dashboard = DashboardState::Loaded(data);
            }
            Some(Ok(Err(_))) | Some(Err(TryRecvError::Disconnected)) => {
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
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Frame::central_panel(ui.style()).show(ui, |ui| DesktopApp::ui(self, ui));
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
                "{:.2} GB",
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
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(egui::RichText::new(&file.name).strong());
                        ui.label(format!("{} · {}", file.source, file.media_type));
                        ui.label(format!("{:.2} MB", file.size_bytes as f64 / 1_048_576.0));
                        ui.label(if file.exists { "No disco" } else { "Ausente" });
                    });
                });
                ui.add_space(4.0);
            }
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
                size_bytes: 4096,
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

        if std::env::var_os("LV_DESKTOP_CAPTURE").is_some() {
            let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../docs/desktop-evidence/issue-99/dashboard-dark-1280x800.png");
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create screenshot evidence folder");
            }
            image.save(path).expect("save desktop screenshot evidence");
        }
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
