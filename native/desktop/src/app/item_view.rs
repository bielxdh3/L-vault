//! Actions on one thing chosen on another screen: deleting a stored file, and checking what one
//! backup sealed. Both are confirmed and run like the maintenance routines.

use std::path::PathBuf;

use eframe::egui::{self, WidgetInfo, accesskit::Role};

use super::maintenance_view::Upkeep;
use super::{DesktopApp, announced, field};
use crate::maintenance::{DELETE, VERIFY, delete_arguments, verify_arguments};

#[derive(Default)]
pub(super) struct ItemActions {
    pub(super) removal: Upkeep,
    pub(super) verify: Upkeep,
    // The manifest check's form, and why it cannot be asked for yet.
    run: String,
    sha256: String,
    problem: Option<&'static str>,
}

impl ItemActions {
    pub(super) fn forget_questions(&mut self) {
        self.removal.forget_question();
        self.verify.forget_question();
        self.run.clear();
        self.sha256.clear();
        self.problem = None;
    }

    // Returns the file and vault whose successful deletion needs a refresh.
    pub(super) fn poll(&mut self, context: &egui::Context) -> Option<(PathBuf, String)> {
        self.verify.poll(context);
        if self.removal.poll(context) {
            self.removal.completed_target()
        } else {
            None
        }
    }
}

/// A button that asks to delete one stored file; `removable` is false while that cannot start.
pub(super) fn delete_button(ui: &mut egui::Ui, name: &str, removable: bool) -> bool {
    let button = ui.add_enabled(removable, egui::Button::new("Excluir do cofre…"));
    let spoken = format!("Excluir do cofre: {name}");
    button.widget_info(|| WidgetInfo::labeled(Role::Button, removable, &spoken));
    if button.gained_focus() {
        button.scroll_to_me(None);
    }
    button.clicked()
}

fn subject(stored: &str) -> String {
    format!("Arquivo: {stored}")
}

impl DesktopApp {
    // Shown with the item it is about; progress and the answer also stay on the lists.
    pub(super) fn removal_card(&mut self, ui: &mut egui::Ui, stored: Option<&str>) {
        let Some(root) = self.dashboard_root.clone() else {
            return;
        };
        let elsewhere = stored.map(subject);
        if self
            .actions
            .removal
            .asks_about_other_than(elsewhere.as_deref())
        {
            return;
        }
        self.actions.removal.show(ui, &root, self.busy);
    }

    pub(super) fn ask_removal(&mut self, context: &egui::Context, stored: String) {
        if let Some(root) = self.dashboard_root.clone() {
            let arguments = delete_arguments(&stored);
            let subject = Some(subject(&stored));
            self.actions
                .removal
                .ask(&DELETE, root, arguments, subject, self.program);
            context.request_repaint();
        }
    }

    pub(super) fn manifest_check(&mut self, ui: &mut egui::Ui) {
        let Some(root) = self.dashboard_root.clone() else {
            return;
        };
        let ready = self.actions.verify.idle() && !self.busy;
        let actions = &mut self.actions;
        let mut asked = false;
        // One row for each field, so a narrow window never parts a label from its box.
        ui.horizontal(|ui| {
            asked |= field(ui, "Número do backup", "", &mut actions.run);
        });
        ui.horizontal(|ui| {
            asked |= field(
                ui,
                "SHA-256 do manifesto (opcional)",
                "",
                &mut actions.sha256,
            );
            asked |= ui
                .add_enabled(ready, egui::Button::new("Verificar manifesto"))
                .clicked();
        });
        if asked && ready {
            match verify_arguments(&actions.run, &actions.sha256) {
                Ok(arguments) => {
                    actions.problem = None;
                    let subject = Some(format!("Backup número {}", actions.run.trim()));
                    actions
                        .verify
                        .ask(&VERIFY, root.clone(), arguments, subject, self.program);
                    ui.ctx().request_repaint();
                }
                Err(problem) => actions.problem = Some(problem),
            }
        }
        if let Some(problem) = self.actions.problem {
            announced(ui, problem);
        }
        self.actions.verify.show(ui, &root, self.busy);
        ui.add_space(8.0);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use egui_kittest::{Harness, kittest::Queryable as _};

    use super::super::tests::evidence_path;
    use super::super::{DashboardState, Screen};
    use super::*;
    use crate::dashboard::DashboardData;
    use crate::gmail::GmailMessage;
    use crate::maintenance::Outcome;

    type Calls = Arc<Mutex<Vec<(&'static str, Vec<String>)>>>;

    // The stored spelling differs from the resolved file, which is what must not be sent.
    const STORED: &str = "C:/synthetic-vault/vault/./mensagem.eml";

    fn app(screen: Screen) -> (DesktopApp, Calls) {
        let calls = Calls::default();
        let seen = calls.clone();
        let mut app = DesktopApp {
            screen,
            dashboard_root: Some(PathBuf::from("C:/synthetic-vault")),
            dashboard: DashboardState::Loaded(DashboardData::default()),
            program: || Some(PathBuf::from("synthetic-localvault")),
            opened: Some(7),
            message: Some(GmailMessage {
                id: 7,
                subject: "Orçamento sintético".to_owned(),
                file: Some(PathBuf::from("C:/synthetic-vault/vault/mensagem.eml")),
                path: Some(STORED.to_owned()),
                ..GmailMessage::default()
            }),
            ..DesktopApp::default()
        };
        let runner = move |_: &std::path::Path,
                           _: &std::path::Path,
                           task: &crate::maintenance::Task,
                           arguments: &[std::ffi::OsString]| {
            let arguments = arguments
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect();
            seen.lock().expect("calls").push((task.command, arguments));
            Ok(Outcome {
                code: Some(1),
                output: "synthetic answer".to_owned(),
                log: PathBuf::from("synthetic.log"),
            })
        };
        app.actions.removal.runner = Arc::new(runner.clone());
        app.actions.verify.runner = Arc::new(runner);
        (app, calls)
    }

    fn harness(app: DesktopApp, width: f32, height: f32) -> Harness<'static, DesktopApp> {
        Harness::builder()
            .with_size(egui::vec2(width, height))
            .with_theme(egui::Theme::Dark)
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
            let actions = &harness.state().actions;
            // A question waiting for an answer is not idle either.
            if actions.removal.settled() && actions.verify.settled() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        harness.step();
        harness.step();
    }

    #[test]
    fn dashboard_recent_files_offer_safe_open_save_and_delete_actions() {
        let (mut app, _) = app(Screen::Dashboard);
        app.dashboard = DashboardState::Loaded(DashboardData {
            recent_files: vec![
                crate::dashboard::DashboardFile {
                    name: "praia.jpg".to_owned(),
                    source: "Fotos".to_owned(),
                    media_type: "photo".to_owned(),
                    size_bytes: 10,
                    exists: true,
                },
                crate::dashboard::DashboardFile {
                    name: "notas.txt".to_owned(),
                    source: "Arquivo".to_owned(),
                    media_type: "file".to_owned(),
                    size_bytes: 12,
                    exists: true,
                },
            ],
            ..DashboardData::default()
        });
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();

        harness.get_by_role_and_label(Role::Button, "Abrir no aplicativo padrão: praia.jpg");
        harness.get_by_role_and_label(Role::Button, "Salvar cópia: notas.txt");
        harness.get_by_role_and_label(Role::Button, "Excluir do cofre: notas.txt");
        assert!(
            harness
                .query_by_label("Abrir no aplicativo padrão: notas.txt")
                .is_none()
        );
    }

    #[test]
    fn gmail_attachments_offer_save_copy_without_revealing_the_source() {
        let (mut app, _) = app(Screen::Gmail);
        app.message = Some(GmailMessage {
            attachments: vec![crate::gmail::GmailAttachment {
                name: "relatorio.txt".to_owned(),
                mime_type: "text/plain".to_owned(),
                size_bytes: 12,
                file: Some(PathBuf::from(
                    "C:/synthetic-vault/vault/gmail/attachments/relatorio.txt",
                )),
            }],
            ..GmailMessage::default()
        });
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();

        harness.get_by_role_and_label(Role::Button, "Salvar cópia: relatorio.txt");
        assert!(
            harness
                .query_by_label("Mostrar na pasta: relatorio.txt")
                .is_none()
        );
    }

    #[test]
    fn a_file_is_deleted_only_after_being_confirmed_and_by_its_stored_path() {
        let (app, calls) = app(Screen::Gmail);
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();

        press(&mut harness, "Excluir do cofre: arquivo do e-mail");
        harness.get_by_label(
            "Apaga o arquivo selecionado e o retira do índice. Para um e-mail, também apaga o texto, o HTML e os anexos não compartilhados. Arquivos compartilhados permanecem. Não há como desfazer.",
        );
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Cancelar")
                .is_focused()
        );
        press(&mut harness, "Cancelar");
        assert!(calls.lock().expect("calls").is_empty());

        press(&mut harness, "Excluir do cofre: arquivo do e-mail");
        press(&mut harness, "Excluir definitivamente");

        assert_eq!(
            *calls.lock().expect("calls"),
            [("delete-file", vec!["--".to_owned(), STORED.to_owned()])]
        );
        let result = format!("Arquivo: {STORED} — Resultado: terminou com erro (código 1).");
        harness.get_by_role_and_label(Role::Status, &result);
    }

    #[test]
    fn navigating_away_dismisses_a_pending_delete_confirmation() {
        let (app, calls) = app(Screen::Gmail);
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();

        press(&mut harness, "Excluir do cofre: arquivo do e-mail");
        assert!(!harness.state().actions.removal.idle());

        harness
            .get_by_role_and_label(Role::Button, "Dashboard")
            .click();
        harness.step();

        assert_eq!(harness.state().screen, Screen::Dashboard);
        assert!(harness.state().actions.removal.idle());
        assert!(calls.lock().expect("calls").is_empty());
    }

    #[test]
    fn removal_progress_and_result_name_the_file_after_another_message_is_opened() {
        let (mut app, _) = app(Screen::Gmail);
        let (started, wait_for_start) = std::sync::mpsc::channel();
        let (finish, wait_to_finish) = std::sync::mpsc::channel();
        let wait_to_finish = std::sync::Mutex::new(wait_to_finish);
        app.actions.removal.runner = Arc::new(move |_, _, _, _| {
            started
                .send(())
                .expect("test is waiting for delete to start");
            wait_to_finish
                .lock()
                .expect("test wait lock")
                .recv()
                .expect("test finishes the synthetic delete");
            Ok(Outcome {
                code: Some(1),
                output: "synthetic answer".to_owned(),
                log: PathBuf::from("synthetic.log"),
            })
        });
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();

        press(&mut harness, "Excluir do cofre: arquivo do e-mail");
        harness
            .get_by_role_and_label(Role::Button, "Excluir definitivamente")
            .click();
        harness.step();
        wait_for_start
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("delete starts");

        harness.state_mut().message = Some(GmailMessage {
            id: 8,
            subject: "Outro e-mail".to_owned(),
            path: Some("C:/synthetic-vault/vault/outro.eml".to_owned()),
            ..GmailMessage::default()
        });
        harness.step();
        let progress = format!("Arquivo: {STORED} — Executando… Fechar a janela não interrompe.");
        harness.get_by_role_and_label(Role::Status, &progress);

        finish.send(()).expect("synthetic delete is running");
        for _ in 0..100 {
            harness.step();
            if harness.state().actions.removal.idle() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let result = format!("Arquivo: {STORED} — Resultado: terminou com erro (código 1).");
        harness.get_by_role_and_label(Role::Status, &result);
    }

    #[test]
    fn successful_deletion_preserves_another_message_opened_while_it_runs() {
        let (mut app, _) = app(Screen::Gmail);
        let (started, wait_for_start) = std::sync::mpsc::channel();
        let (finish, wait_to_finish) = std::sync::mpsc::channel();
        let wait_to_finish = std::sync::Mutex::new(wait_to_finish);
        app.actions.removal.runner = Arc::new(move |_, _, _, _| {
            started
                .send(())
                .expect("test is waiting for delete to start");
            wait_to_finish
                .lock()
                .expect("test wait lock")
                .recv()
                .expect("test finishes the synthetic delete");
            Ok(Outcome {
                code: Some(0),
                output: "synthetic answer".to_owned(),
                log: PathBuf::from("synthetic.log"),
            })
        });
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();

        press(&mut harness, "Excluir do cofre: arquivo do e-mail");
        harness
            .get_by_role_and_label(Role::Button, "Excluir definitivamente")
            .click();
        harness.step();
        wait_for_start
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("delete starts");

        harness.state_mut().opened = Some(8);
        harness.state_mut().message = Some(GmailMessage {
            id: 8,
            subject: "Outro e-mail".to_owned(),
            path: Some("C:/synthetic-vault/vault/outro.eml".to_owned()),
            ..GmailMessage::default()
        });

        finish.send(()).expect("synthetic delete is running");
        for _ in 0..100 {
            harness.step();
            if harness.state().actions.removal.idle() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        assert_eq!(harness.state().opened, Some(8));
        assert_eq!(
            harness
                .state()
                .message
                .as_ref()
                .map(|message| message.subject.as_str()),
            Some("Outro e-mail")
        );
    }

    #[test]
    fn deletion_result_is_shown_after_returning_from_another_screen() {
        let (mut app, _) = app(Screen::Gmail);
        let (started, wait_for_start) = std::sync::mpsc::channel();
        let (finish, wait_to_finish) = std::sync::mpsc::channel();
        let wait_to_finish = std::sync::Mutex::new(wait_to_finish);
        app.actions.removal.runner = Arc::new(move |_, _, _, _| {
            started
                .send(())
                .expect("test is waiting for delete to start");
            wait_to_finish
                .lock()
                .expect("test wait lock")
                .recv()
                .expect("test finishes the synthetic delete");
            Ok(Outcome {
                code: Some(1),
                output: "synthetic answer".to_owned(),
                log: PathBuf::from("synthetic.log"),
            })
        });
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();

        press(&mut harness, "Excluir do cofre: arquivo do e-mail");
        harness
            .get_by_role_and_label(Role::Button, "Excluir definitivamente")
            .click();
        harness.step();
        wait_for_start
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("delete starts");

        harness
            .get_by_role_and_label(Role::Button, "Dashboard")
            .click();
        harness.step();
        finish.send(()).expect("synthetic delete is running");
        for _ in 0..100 {
            harness.step();
            if harness.state().actions.removal.idle() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(harness.state().screen, Screen::Dashboard);
        assert!(harness.state().actions.removal.idle());

        harness.get_by_role_and_label(Role::Button, "Gmail").click();
        harness.step();

        let result = format!("Arquivo: {STORED} — Resultado: terminou com erro (código 1).");
        harness.get_by_role_and_label(Role::Status, &result);
    }

    #[test]
    fn a_manifest_check_refuses_a_bad_number_and_sends_a_good_one() {
        let (app, calls) = app(Screen::Backups);
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();

        press(&mut harness, "Verificar manifesto");
        harness.get_by_role_and_label(Role::Status, "O número do backup é um inteiro positivo.");

        harness.state_mut().actions.run = " 12 ".to_owned();
        press(&mut harness, "Verificar manifesto");
        press(&mut harness, "Executar");

        assert_eq!(
            *calls.lock().expect("calls"),
            [("verify-backup-manifest", vec!["12".to_owned()])]
        );
    }

    #[test]
    fn delete_question_and_manifest_check_each_has_a_1280_pixel_render() {
        for (screen, name, button) in [
            (
                Screen::Gmail,
                "delete-confirm-dark",
                "Excluir do cofre: arquivo do e-mail",
            ),
            (
                Screen::Backups,
                "manifest-confirm-dark",
                "Verificar manifesto",
            ),
        ] {
            for (width, height) in [(1280, 800), (900, 620)] {
                let (mut app, _) = app(screen);
                app.actions.run = "12".to_owned();
                let mut harness = harness(app, width as f32, height as f32);
                harness.step();
                press(&mut harness, button);
                harness.run();

                harness.get_by_role_and_label(Role::Button, "Cancelar");
                let image = harness.render().expect("render an item action");
                assert_eq!(image.dimensions(), (width, height));
                if let Some(path) = evidence_path(&format!("{name}-{width}x{height}.png")) {
                    image.save(path).expect("save desktop screenshot evidence");
                }
            }
        }
    }
}
