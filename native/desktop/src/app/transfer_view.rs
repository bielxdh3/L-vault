//! The Restaurar and Réplica screens: fill in, simulate, confirm and copy.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{self, WidgetInfo, accesskit::Role};

use super::{BUSY, DesktopApp, NO_PROGRAM, Reader, Screen, announced, field, message_card};
use crate::transfer::{self, Kind, Order, RESTORE_LIMIT, Report};

type Runner = Arc<dyn Fn(&Path, &Path, &Order, bool) -> Result<Report, String> + Send + Sync>;

const MEDIA: [(&str, &str); 5] = [
    ("all", "Tudo"),
    ("email", "E-mails"),
    ("gmail_attachment", "Anexos do Gmail"),
    ("photo", "Fotos"),
    ("video", "Vídeos"),
];
const CONFLICTS: [(&str, &str); 3] = [
    ("skip", "Manter o que já existe"),
    ("rename", "Copiar com outro nome"),
    ("overwrite", "Sobrescrever"),
];

// One finished step.
struct Finished {
    program: Option<PathBuf>,
    answer: Result<Report, String>,
}

// The step last asked for, with the vault it belongs to.
struct Step {
    order: Order,
    root: PathBuf,
    execute: bool,
    // `None` while it runs.
    finished: Option<Finished>,
}

struct Side {
    draft: Order,
    step: Option<Step>,
    confirm: bool,
    focus: bool,
    read: Reader<Finished>,
}

impl Side {
    fn new(kind: Kind) -> Self {
        Self {
            draft: Order::new(kind),
            step: None,
            confirm: false,
            focus: false,
            read: Reader::new("lvault-transfer"),
        }
    }

    fn running(&self) -> bool {
        self.step
            .as_ref()
            .is_some_and(|step| step.finished.is_none())
    }
}

pub(super) struct Transfers {
    restore: Side,
    replica: Side,
    // The tests replace the command line.
    runner: Runner,
    pick: Option<Kind>,
}

impl Default for Transfers {
    fn default() -> Self {
        Self {
            restore: Side::new(Kind::Restore),
            replica: Side::new(Kind::Replica),
            runner: Arc::new(transfer::run),
            pick: None,
        }
    }
}

impl Transfers {
    fn side(&mut self, kind: Kind) -> &mut Side {
        match kind {
            Kind::Restore => &mut self.restore,
            Kind::Replica => &mut self.replica,
        }
    }

    // The form names folders and backups of one vault. A step under way is kept: it happens anyway.
    pub(super) fn forget_forms(&mut self) {
        for (side, kind) in [
            (&mut self.restore, Kind::Restore),
            (&mut self.replica, Kind::Replica),
        ] {
            side.draft = Order::new(kind);
            // Its dialog is drawn only over the vault it was asked about, and it locks the form.
            side.confirm = false;
            side.focus = false;
        }
    }

    // A step keeps going whichever screen or vault is shown.
    pub(super) fn poll(&mut self, context: &egui::Context) {
        for side in [&mut self.restore, &mut self.replica] {
            if let Some(result) = side.read.poll(context)
                && let Some(step) = &mut side.step
            {
                step.finished = Some(result.unwrap_or_else(|_| Finished {
                    program: None,
                    answer: Err("A tarefa terminou sem resposta.".to_owned()),
                }));
                context.request_repaint();
            }
        }
    }

    fn start(
        &mut self,
        order: Order,
        root: PathBuf,
        execute: bool,
        program: impl FnOnce() -> Option<PathBuf> + Send + 'static,
    ) {
        let runner = self.runner.clone();
        let side = self.side(order.kind);
        let (asked, vault) = (order.clone(), root.clone());
        side.confirm = false;
        side.step = Some(Step {
            order,
            root,
            execute,
            finished: None,
        });
        side.read.start(move || {
            let program = program();
            let answer = match &program {
                Some(program) => {
                    let root = std::path::absolute(&vault).unwrap_or_else(|_| vault.clone());
                    runner(program, &root, &asked, execute)
                }
                None => Err(NO_PROGRAM.to_owned()),
            };
            Ok(Finished { program, answer })
        });
        // A copy that could not start is reported, not forgotten.
        if !side.read.pending()
            && let Some(step) = &mut side.step
        {
            step.finished = Some(Finished {
                program: None,
                answer: Err("Não foi possível iniciar a tarefa.".to_owned()),
            });
        }
    }
}

impl DesktopApp {
    pub(super) fn transfer_content(&mut self, ui: &mut egui::Ui, kind: Kind) {
        let (title, subtitle) = match kind {
            Kind::Restore => (
                "Restaurar",
                "Copie arquivos do cofre para outra pasta. Simule antes de restaurar.",
            ),
            Kind::Replica => (
                "Réplica de arquivos",
                "Cópia incremental e verificada do cofre em um destino separado.",
            ),
        };
        self.header(ui, title, subtitle);
        let Some(root) = self.dashboard_root.clone() else {
            message_card(ui, "Nenhum cofre aberto", "Abra um cofre para continuar.");
            return;
        };
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| self.transfer_body(ui, kind, root));
    }

    fn transfer_body(&mut self, ui: &mut egui::Ui, kind: Kind, root: PathBuf) {
        let program = self.program;
        let busy = self.busy;
        let side = self.transfers.side(kind);
        let running = side.running();
        let mut pick = false;
        let mut simulate = false;
        let mut submitted = false;
        ui.add_enabled_ui(!running && !side.confirm, |ui| {
            ui.horizontal_wrapped(|ui| {
                let hint = match kind {
                    Kind::Restore => "",
                    Kind::Replica => "vazio usa o configurado",
                };
                submitted |= field(ui, "Pasta de destino", hint, &mut side.draft.destination);
                pick = ui.button("Escolher pasta…").clicked();
            });
            if kind == Kind::Restore {
                ui.horizontal_wrapped(|ui| {
                    options(ui, "Conteúdo", &mut side.draft.media, &MEDIA);
                    options(ui, "Se já existir", &mut side.draft.conflict, &CONFLICTS);
                });
                ui.horizontal_wrapped(|ui| {
                    submitted |= field(ui, "Limite de arquivos", "", &mut side.draft.limit);
                    submitted |= field(ui, "Número do backup", "", &mut side.draft.backup_run);
                });
            }
        });
        let problem = side.draft.problem();
        if let Some(problem) = problem {
            announced(ui, problem);
        }
        ui.add_space(8.0);
        let simulate_label = match kind {
            Kind::Restore => "Simular restauração",
            Kind::Replica => "Simular réplica",
        };
        let idle = !running && !side.confirm;
        simulate |= ui
            .add_enabled(idle && problem.is_none(), egui::Button::new(simulate_label))
            .clicked();
        simulate |= submitted && idle && problem.is_none();

        // An answer counts only for the vault and the form it was asked with.
        let mut execute = None;
        if let Some(step) = &side.step {
            if step.root != root {
                match &step.finished {
                    None => announced(ui, "Há uma cópia ou simulação em andamento em outro cofre."),
                    // Shown here too: the next simulation replaces it.
                    Some(finished) if step.execute => {
                        let heading = format!("Última cópia em {}", step.root.display());
                        render_copy(ui, &heading, &finished.answer);
                    }
                    Some(_) => {}
                }
            } else {
                match &step.finished {
                    None if step.execute => announced(
                        ui,
                        "Copiando e verificando… Fechar a janela não interrompe.",
                    ),
                    None => announced(ui, "Simulando…"),
                    Some(finished) if step.order != side.draft => {
                        if step.execute {
                            render_copy(ui, "Última cópia", &finished.answer);
                        } else {
                            announced(ui, "Os campos mudaram. Simule novamente.");
                        }
                    }
                    Some(finished) => match &finished.answer {
                        Err(error) => announced(ui, error),
                        Ok(report) => {
                            let heading = if step.execute {
                                "Resultado"
                            } else {
                                "Simulação"
                            };
                            render_report(ui, heading, report);
                            if report.executable {
                                execute = finished
                                    .program
                                    .clone()
                                    .map(|program| (step.order.clone(), report.clone(), program));
                            }
                        }
                    },
                }
            }
        }

        let mut confirmed = None;
        if let Some((mut order, report, program)) = execute {
            let (verb, question) = match kind {
                Kind::Restore => ("Restaurar", "Restaurar os arquivos?"),
                Kind::Replica => ("Copiar", "Copiar para a réplica?"),
            };
            // The replica goes exactly where the simulation said.
            if let Some(destination) = &report.destination {
                order.destination = destination.clone();
            }
            // The replica waits for the backup lock, so it is not offered while one is held.
            let free = !(busy && kind == Kind::Replica);
            if !free {
                announced(ui, BUSY);
            }
            if side.confirm {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let response = ui.heading(question);
                    response.widget_info(|| WidgetInfo::labeled(Role::Heading, true, question));
                    ui.label(format!("Cofre: {}", root.display()));
                    ui.label(format!("Destino: {}", order.destination));
                    ui.label(format!("Programa: {}", program.display()));
                    if kind == Kind::Restore && order.conflict == "overwrite" {
                        ui.label("Arquivos existentes no destino serão sobrescritos.");
                    }
                    ui.horizontal(|ui| {
                        let cancel = ui.button("Cancelar");
                        if std::mem::take(&mut side.focus) {
                            cancel.request_focus();
                            cancel.scroll_to_me(None);
                        }
                        if cancel.clicked()
                            || ui.input(|input| input.key_pressed(egui::Key::Escape))
                        {
                            side.confirm = false;
                            ui.ctx().request_repaint();
                        } else if ui.add_enabled(free, egui::Button::new(verb)).clicked() {
                            confirmed = Some((order.clone(), program.clone()));
                        }
                    });
                });
            } else if ui
                .add_enabled(free, egui::Button::new(format!("{verb}…")))
                .clicked()
            {
                side.confirm = true;
                side.focus = true;
                ui.ctx().request_repaint();
            }
        }

        if pick {
            self.transfers.pick = Some(kind);
        }
        if simulate {
            let order = self.transfers.side(kind).draft.clone();
            self.transfers.start(order, root, false, program);
            ui.ctx().request_repaint();
        } else if let Some((order, found)) = confirmed {
            // The form shows what is being copied, so the result stays with it.
            self.transfers.side(kind).draft = order.clone();
            self.transfers.start(order, root, true, move || Some(found));
            ui.ctx().request_repaint();
        }
    }

    // Only the window shell has the parent handle the dialog needs.
    pub(super) fn choose_destination(&mut self, parent: &eframe::Frame) {
        let Some(kind) = self.transfers.pick.take() else {
            return;
        };
        debug_assert!(matches!(self.screen, Screen::Restore | Screen::Replica));
        if let Some(folder) = rfd::FileDialog::new()
            .set_parent(parent)
            .set_title("Escolher a pasta de destino")
            .pick_folder()
        {
            self.transfers.side(kind).draft.destination = folder.display().to_string();
        }
    }
}

fn options(ui: &mut egui::Ui, label: &str, value: &mut String, choices: &[(&str, &str)]) {
    let label = ui.label(label);
    let shown = choices
        .iter()
        .find(|(key, _)| *key == value.as_str())
        .map_or("", |(_, name)| *name);
    egui::ComboBox::from_id_salt(label.id)
        .width(190.0)
        .selected_text(shown)
        .show_ui(ui, |ui| {
            for (key, name) in choices {
                ui.selectable_value(value, (*key).to_owned(), *name);
            }
        })
        .response
        .labelled_by(label.id);
}

// The end of a real copy whose form is no longer on screen. A failure is said as much as a success.
fn render_copy(ui: &mut egui::Ui, heading: &str, answer: &Result<Report, String>) {
    match answer {
        Ok(report) => render_report(ui, heading, report),
        Err(error) => announced(ui, &format!("{heading}: {error}")),
    }
}

fn render_report(ui: &mut egui::Ui, heading: &str, report: &Report) {
    ui.add_space(12.0);
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        let response = ui.heading(heading);
        response.widget_info(|| WidgetInfo::labeled(Role::Heading, true, heading));
        announced(ui, report.status_text());
        if let Some(destination) = &report.destination {
            ui.label(format!("Destino: {destination}"));
        }
        for (name, count) in &report.counts {
            ui.label(format!("{name}: {count}"));
        }
        if report.capped {
            ui.label(format!(
                "A restauração para em {RESTORE_LIMIT} arquivos; pode haver mais no cofre."
            ));
        }
        for error in &report.errors {
            ui.label(format!("Erro: {error}"));
        }
    });
    ui.add_space(8.0);
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use egui_kittest::{
        Harness,
        kittest::{NodeT as _, Queryable as _},
    };

    use super::super::DashboardState;
    use super::*;
    use crate::dashboard::DashboardData;

    type Calls = Arc<Mutex<Vec<(Order, bool)>>>;

    fn plan(kind: Kind) -> Report {
        let text = match kind {
            Kind::Restore => {
                r#"{"status":"planned","counts":{"selected":2,"errors":0},"items":[{"action":"copy","status":"planned"},{"action":"skip","status":"skipped"}]}"#
            }
            Kind::Replica => {
                r#"{"status":"planned","destination":"C:\\replica","counts":{"selected":3},"errors":[]}"#
            }
        };
        transfer::parse(kind, false, text).expect("synthetic plan")
    }

    fn app(screen: Screen) -> (DesktopApp, Calls) {
        let calls = Calls::default();
        let seen = calls.clone();
        let mut app = DesktopApp {
            screen,
            dashboard_root: Some(PathBuf::from("C:/synthetic-vault")),
            dashboard: DashboardState::Loaded(DashboardData::default()),
            program: || Some(PathBuf::from("synthetic-localvault")),
            ..DesktopApp::default()
        };
        app.transfers.runner = Arc::new(move |_, _, order, execute| {
            seen.lock().expect("calls").push((order.clone(), execute));
            Ok(plan(order.kind))
        });
        (app, calls)
    }

    fn harness(
        app: DesktopApp,
        width: f32,
        height: f32,
        theme: egui::Theme,
    ) -> Harness<'static, DesktopApp> {
        Harness::builder()
            .with_size(egui::vec2(width, height))
            .with_theme(theme)
            .build_ui_state(
                |ui, app: &mut DesktopApp| {
                    egui::Frame::central_panel(ui.style()).show(ui, |ui| app.ui(ui));
                },
                app,
            )
    }

    fn press(harness: &mut Harness<'_, DesktopApp>, button: &str) {
        harness.get_by_role_and_label(Role::Button, button).click();
        for _ in 0..500 {
            harness.step();
            let app = harness.state();
            if !app.transfers.restore.running() && !app.transfers.replica.running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        harness.step();
        harness.step();
    }

    #[test]
    fn a_restore_is_simulated_and_confirmed_before_anything_is_copied() {
        let (mut app, calls) = app(Screen::Restore);
        app.transfers.restore.draft.destination = destination();
        let mut harness = harness(app, 1160.0, 760.0, egui::Theme::Dark);
        harness.step();
        assert!(
            harness
                .query_by_role_and_label(Role::Button, "Restaurar…")
                .is_none()
        );

        press(&mut harness, "Simular restauração");
        press(&mut harness, "Restaurar…");
        harness.get_by_role_and_label(Role::Heading, "Restaurar os arquivos?");
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Cancelar")
                .is_focused()
        );
        press(&mut harness, "Cancelar");
        assert_eq!(calls.lock().expect("calls").len(), 1);

        press(&mut harness, "Restaurar…");
        // The navigation button has the same name without the ellipsis.
        let confirm = harness
            .get_all_by_role_and_label(Role::Button, "Restaurar")
            .last()
            .expect("confirm button");
        confirm.click();
        for _ in 0..500 {
            harness.step();
            if calls.lock().expect("calls").len() == 2
                && !harness.state().transfers.restore.running()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let calls = calls.lock().expect("calls");
        assert_eq!(calls.len(), 2);
        assert!(!calls[0].1 && calls[1].1);
        assert_eq!(calls[0].0, calls[1].0);
    }

    fn destination() -> String {
        std::env::temp_dir()
            .join("lvault-restore")
            .display()
            .to_string()
    }

    #[test]
    fn changing_the_form_withdraws_the_simulated_plan() {
        let (mut app, _) = app(Screen::Restore);
        app.transfers.restore.draft.destination = destination();
        let mut harness = harness(app, 1160.0, 760.0, egui::Theme::Dark);
        harness.step();
        press(&mut harness, "Simular restauração");
        harness.get_by_role_and_label(Role::Button, "Restaurar…");

        harness.state_mut().transfers.restore.draft.conflict = "overwrite".to_owned();
        harness.step();
        harness.step();

        assert!(
            harness
                .query_by_role_and_label(Role::Button, "Restaurar…")
                .is_none()
        );
    }

    #[test]
    fn another_vault_starts_with_empty_transfer_forms() {
        let (mut app, _) = app(Screen::Restore);
        app.transfers.restore.draft.destination = destination();
        app.transfers.replica.draft.destination = destination();

        app.load_root(std::env::temp_dir().join("lvault-another-vault"));

        assert_eq!(app.transfers.restore.draft, Order::new(Kind::Restore));
        assert_eq!(app.transfers.replica.draft, Order::new(Kind::Replica));
    }

    #[test]
    fn another_vault_closes_an_open_confirmation() {
        let (mut app, _) = app(Screen::Restore);
        app.transfers.restore.draft.destination = destination();
        let mut harness = harness(app, 1160.0, 760.0, egui::Theme::Dark);
        harness.step();
        press(&mut harness, "Simular restauração");
        press(&mut harness, "Restaurar…");
        harness.state_mut().transfers.replica.confirm = true;

        harness
            .state_mut()
            .load_root(std::env::temp_dir().join("lvault-another-vault"));
        harness.step();
        harness.step();

        assert!(!harness.state().transfers.restore.confirm);
        assert!(!harness.state().transfers.replica.confirm);
        assert!(
            !harness
                .get_by_role_and_label(Role::Button, "Escolher pasta…")
                .accesskit_node()
                .is_disabled()
        );
    }

    #[test]
    fn a_failed_copy_is_reported_after_the_form_or_the_vault_changed() {
        for (vault, shown) in [
            ("C:/synthetic-vault", "Última cópia: falha sintética"),
            (
                "C:/other-vault",
                "Última cópia em C:/other-vault: falha sintética",
            ),
        ] {
            let (mut app, _) = app(Screen::Restore);
            // The form on screen is empty, so it is not the one that was copied.
            app.transfers.restore.step = Some(Step {
                order: Order {
                    destination: destination(),
                    ..Order::new(Kind::Restore)
                },
                root: PathBuf::from(vault),
                execute: true,
                finished: Some(Finished {
                    program: None,
                    answer: Err("falha sintética".to_owned()),
                }),
            });
            let mut harness = harness(app, 1160.0, 760.0, egui::Theme::Dark);
            harness.step();

            harness.get_by_role_and_label(Role::Status, shown);
        }
    }

    #[test]
    fn a_replica_is_not_offered_while_a_backup_holds_the_lock() {
        let (app, _) = app(Screen::Replica);
        let mut harness = harness(app, 1160.0, 760.0, egui::Theme::Dark);
        harness.step();
        press(&mut harness, "Simular réplica");
        harness.state_mut().busy = true;
        // The next probe would read the real folder.
        harness.state_mut().followed_at = std::time::Instant::now();
        harness.step();

        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Copiar…")
                .accesskit_node()
                .is_disabled()
        );
    }

    #[test]
    fn each_transfer_screen_has_a_1280_pixel_render() {
        for (screen, theme, name) in [
            (Screen::Restore, egui::Theme::Dark, "restore-dark"),
            (Screen::Replica, egui::Theme::Light, "replica-light"),
        ] {
            for (width, height) in [(1280, 800), (900, 620)] {
                let (mut app, _) = app(screen);
                app.transfers.restore.draft.destination = destination();
                let mut harness = harness(app, width as f32, height as f32, theme);
                harness.step();
                press(
                    &mut harness,
                    if screen == Screen::Restore {
                        "Simular restauração"
                    } else {
                        "Simular réplica"
                    },
                );
                // Every area stays reachable in the smallest window.
                let last = harness.get_by_role_and_label(Role::Button, "Configuração");
                assert!(last.rect().bottom() <= height as f32);

                let image = harness.render().expect("render a transfer screen");
                assert_eq!(image.dimensions(), (width, height));
                if let Some(path) =
                    super::super::tests::evidence_path(&format!("{name}-{width}x{height}.png"))
                {
                    image.save(path).expect("save desktop screenshot evidence");
                }
            }
        }
    }
}
