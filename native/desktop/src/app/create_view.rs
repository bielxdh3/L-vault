//! Creating a vault asks for a folder and a short confirmation before running `init`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{self, accesskit::Role};

use super::{Reader, announced, heading};
use crate::dashboard::DashboardError;
use crate::runner;

type Runner = Arc<dyn Fn(&Path, &Path) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Stage {
    Idle,
    Confirm,
    Running,
    Failed,
}

pub(super) struct CreateVault {
    stage: Stage,
    root: Option<PathBuf>,
    focus_cancel: bool,
    focus_create: bool,
    read: Reader<()>,
    pub(super) runner: Runner,
}

impl Default for CreateVault {
    fn default() -> Self {
        Self {
            stage: Stage::Idle,
            root: None,
            focus_cancel: false,
            focus_create: false,
            read: Reader::new("lvault-vault-create"),
            runner: Arc::new(|program, root| {
                runner::init_vault(program, root)
                    .map_err(|_| "Não foi possível criar o cofre.".to_owned())
            }),
        }
    }
}

impl CreateVault {
    pub(super) fn choose(&mut self, root: PathBuf) {
        if matches!(self.stage, Stage::Running) {
            return;
        }
        self.stage = Stage::Confirm;
        self.root = Some(root);
        self.focus_cancel = true;
        self.focus_create = false;
    }

    pub(super) fn busy(&self) -> bool {
        matches!(self.stage, Stage::Running)
    }

    pub(super) fn forget(&mut self) {
        self.stage = Stage::Idle;
        self.root = None;
        self.focus_cancel = false;
        self.focus_create = false;
        self.read = Reader::new(self.read.name);
    }

    pub(super) fn take_focus_return(&mut self) -> bool {
        std::mem::take(&mut self.focus_create)
    }

    /// The new vault's folder once `init` succeeded.
    pub(super) fn poll(&mut self, context: &egui::Context) -> Option<PathBuf> {
        let result = self.read.poll(context)?;
        if !matches!(self.stage, Stage::Running) {
            return None;
        }
        if result.is_ok() {
            self.stage = Stage::Idle;
            return self.root.take();
        }
        self.stage = Stage::Failed;
        None
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, program: fn() -> Option<PathBuf>) {
        match self.stage {
            Stage::Idle => {}
            Stage::Confirm => {
                let root = self.root.clone();
                let focus = std::mem::take(&mut self.focus_cancel);
                let mut answer = None;
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    heading(ui, "Criar cofre nesta pasta?");
                    if let Some(root) = root {
                        ui.label(root.display().to_string());
                    }
                    ui.label(
                        "Cria as pastas e a configuração do cofre. A configuração existente é mantida.",
                    );
                    ui.horizontal(|ui| {
                        let cancel = ui.button("Cancelar");
                        if focus {
                            cancel.request_focus();
                        }
                        if cancel.clicked()
                            || ui.input(|input| input.key_pressed(egui::Key::Escape))
                        {
                            answer = Some(false);
                        } else if ui.button("Criar").clicked() {
                            answer = Some(true);
                        }
                    });
                });
                match answer {
                    Some(false) => {
                        self.stage = Stage::Idle;
                        self.root = None;
                        self.focus_create = true;
                    }
                    Some(true) => self.start(program),
                    None => {}
                }
            }
            Stage::Running => {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    announced(ui, "Criando o cofre…");
                    ui.spinner();
                });
            }
            Stage::Failed => {
                let mut dismiss = false;
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    announced(ui, "Não foi possível criar o cofre.");
                    dismiss = ui.button("Fechar").clicked();
                });
                if dismiss {
                    self.stage = Stage::Idle;
                    self.root = None;
                    self.focus_create = true;
                }
            }
        }
    }

    fn start(&mut self, program: fn() -> Option<PathBuf>) {
        let Some(root) = self.root.clone() else {
            self.stage = Stage::Idle;
            return;
        };
        let runner = self.runner.clone();
        let program = program();
        self.read.start(move || {
            let program = program.ok_or(DashboardError::RootUnavailable)?;
            runner(&program, &root).map_err(|_| DashboardError::IndexUnreadable)
        });
        self.stage = if self.read.pending() {
            Stage::Running
        } else {
            Stage::Failed
        };
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use egui_kittest::{
        Harness,
        kittest::{NodeT as _, Queryable as _},
    };

    use super::super::{DesktopApp, tests::evidence_path};
    use super::*;

    type Calls = Arc<Mutex<Vec<(PathBuf, PathBuf)>>>;

    fn harness(app: DesktopApp) -> Harness<'static, DesktopApp> {
        Harness::new_ui_state(|ui, app: &mut DesktopApp| app.ui(ui), app)
    }

    fn press(harness: &mut Harness<'_, DesktopApp>, label: &str) {
        harness.get_by_role_and_label(Role::Button, label).click();
        harness.step();
        harness.step();
    }

    fn wait(harness: &mut Harness<'_, DesktopApp>, done: impl Fn(&DesktopApp) -> bool) {
        for _ in 0..500 {
            harness.step();
            if done(harness.state()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the vault creation was not published");
    }

    #[test]
    fn creating_a_vault_asks_first_and_only_then_runs_init() {
        let calls: Calls = Arc::default();
        let seen = calls.clone();
        let mut app = DesktopApp {
            program: || Some(PathBuf::from("synthetic-localvault")),
            ..DesktopApp::default()
        };
        app.creation.runner = Arc::new(move |program, root| {
            seen.lock()
                .expect("calls")
                .push((program.to_owned(), root.to_owned()));
            Ok(())
        });
        let mut harness = harness(app);
        harness.step();

        press(&mut harness, "Criar cofre");
        assert!(harness.state().create_requested);
        assert!(calls.lock().expect("calls").is_empty());
        harness.state_mut().create_requested = false;

        let root = PathBuf::from("C:/synthetic-new-vault");
        harness.state_mut().creation.choose(root.clone());
        harness.step();
        harness.step();
        harness.get_by_role_and_label(Role::Heading, "Criar cofre nesta pasta?");
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Cancelar")
                .is_focused()
        );
        press(&mut harness, "Cancelar");
        harness.step();
        assert!(calls.lock().expect("calls").is_empty());
        assert!(harness.query_by_label("Criar cofre nesta pasta?").is_none());
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Criar cofre")
                .is_focused()
        );

        harness.state_mut().creation.choose(root.clone());
        harness.step();
        harness.step();
        press(&mut harness, "Criar");
        wait(&mut harness, |app| {
            !app.creation.read.pending()
                && app.dashboard_root.as_ref() == Some(&root)
                && !app.creation.busy()
        });
        assert_eq!(
            *calls.lock().expect("calls"),
            [(PathBuf::from("synthetic-localvault"), root.clone())]
        );
        assert_eq!(harness.state().dashboard_root, Some(root));
        harness.get_by_role_and_label(Role::Heading, "Visão geral");
    }

    #[test]
    fn a_failed_creation_is_shown_and_can_be_dismissed() {
        let mut app = DesktopApp {
            program: || Some(PathBuf::from("synthetic-localvault")),
            ..DesktopApp::default()
        };
        app.creation.runner = Arc::new(|_, _| Err("falha sintética".to_owned()));
        let mut harness = harness(app);
        harness.state_mut().create_requested = false;
        harness
            .state_mut()
            .creation
            .choose(PathBuf::from("C:/synthetic-new-vault"));
        harness.step();
        harness.step();
        press(&mut harness, "Criar");
        wait(&mut harness, |app| !app.creation.read.pending());
        harness.step();
        harness.get_by_role_and_label(Role::Status, "Não foi possível criar o cofre.");
        assert!(harness.state().dashboard_root.is_none());
        press(&mut harness, "Fechar");
        harness.step();
        assert!(
            harness
                .query_by_label("Não foi possível criar o cofre.")
                .is_none()
        );
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Criar cofre")
                .is_focused()
        );
    }

    #[test]
    fn a_missing_command_line_shows_the_failure_without_opening_anything() {
        let mut app = DesktopApp {
            program: || None,
            ..DesktopApp::default()
        };
        app.creation.runner =
            Arc::new(|_, _| panic!("the runner must not start without a program"));
        let mut harness = harness(app);
        harness
            .state_mut()
            .creation
            .choose(PathBuf::from("C:/synthetic-new-vault"));
        harness.step();
        harness.step();
        press(&mut harness, "Criar");
        wait(&mut harness, |app| !app.creation.read.pending());
        harness.step();
        harness.get_by_role_and_label(Role::Status, "Não foi possível criar o cofre.");
        assert!(harness.state().dashboard_root.is_none());
    }

    #[test]
    fn another_vault_dismisses_the_pending_creation() {
        let mut app = DesktopApp {
            dashboard_root: Some(PathBuf::from("C:/synthetic-old-vault")),
            ..DesktopApp::default()
        };
        app.creation.choose(PathBuf::from("C:/synthetic-new-vault"));

        app.load_root(PathBuf::from("C:/another-synthetic-vault"));

        assert_eq!(app.creation.stage, Stage::Idle);
        assert!(app.creation.root.is_none());
    }

    #[test]
    fn create_vault_has_a_1280_pixel_render() {
        for (theme, shade) in [(egui::Theme::Dark, "dark"), (egui::Theme::Light, "light")] {
            for (width, height) in [(1280_u16, 800_u16), (900, 620)] {
                let mut app = DesktopApp::default();
                app.creation
                    .choose(PathBuf::from("C:/synthetic-vault/novo-cofre"));
                let mut harness = Harness::builder()
                    .with_size(egui::vec2(f32::from(width), f32::from(height)))
                    .with_theme(theme)
                    .build_ui_state(
                        |ui, app: &mut DesktopApp| {
                            egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                        },
                        app,
                    );
                harness.step();
                harness.step();
                harness.get_by_role_and_label(Role::Heading, "Criar cofre nesta pasta?");
                harness.get_by_label("C:/synthetic-vault/novo-cofre");
                let nav = harness.get_by_role_and_label(Role::Button, "Configuração");
                assert!(nav.rect().bottom() <= f32::from(height), "{:?}", nav.rect());
                let image = harness
                    .render()
                    .expect("render the vault creation confirmation");
                assert_eq!(image.dimensions(), (width.into(), height.into()));
                let name = format!("create-vault-confirm-{shade}-{width}x{height}.png");
                if let Some(path) = evidence_path(&name) {
                    image.save(path).expect("save desktop screenshot evidence");
                }
            }
        }
    }

    #[test]
    fn create_vault_failure_has_a_1280_pixel_render() {
        for (theme, shade) in [(egui::Theme::Dark, "dark"), (egui::Theme::Light, "light")] {
            for (width, height) in [(1280_u16, 800_u16), (900, 620)] {
                let mut app = DesktopApp::default();
                app.creation.stage = Stage::Failed;
                let mut harness = Harness::builder()
                    .with_size(egui::vec2(f32::from(width), f32::from(height)))
                    .with_theme(theme)
                    .build_ui_state(
                        |ui, app: &mut DesktopApp| {
                            egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                        },
                        app,
                    );
                harness.step();
                harness.step();
                harness.get_by_role_and_label(Role::Status, "Não foi possível criar o cofre.");
                let image = harness.render().expect("render the vault creation failure");
                assert_eq!(image.dimensions(), (width.into(), height.into()));
                let name = format!("create-vault-error-{shade}-{width}x{height}.png");
                if let Some(path) = evidence_path(&name) {
                    image.save(path).expect("save desktop screenshot evidence");
                }
            }
        }
    }
}
