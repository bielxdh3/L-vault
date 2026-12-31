//! The Manutenção screen: pick a routine, confirm it and read what it answered.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{self, WidgetInfo, accesskit::Role};

use super::{BUSY, DesktopApp, NO_PROGRAM, Reader, announced, message_card};
use crate::maintenance::{self, Outcome, TASKS, Task};
use crate::runner::backup_running;

type Runner =
    Arc<dyn Fn(&Path, &Path, &Task, &[OsString]) -> Result<Outcome, String> + Send + Sync>;

enum Phase {
    // Looking for the command line.
    Searching,
    Asking { program: PathBuf, focus: bool },
    Running,
    Done(Result<Outcome, String>),
}

// The routine last asked for, with the vault it belongs to.
struct Job {
    task: &'static Task,
    root: PathBuf,
    // What was chosen on the screen, and how the question names it.
    arguments: Vec<OsString>,
    subject: Option<String>,
    // Names the e-mail on the short deletion question, so a list row cannot be confused.
    target: Option<String>,
    warning: Option<&'static str>,
    phase: Phase,
}

enum Reply {
    Confirm(PathBuf),
    Cancel,
}

pub(super) struct Upkeep {
    job: Option<Job>,
    search: Reader<Option<PathBuf>>,
    run: Reader<Result<Outcome, String>>,
    // The tests replace the command line.
    pub(super) runner: Runner,
}

impl Default for Upkeep {
    fn default() -> Self {
        Self {
            job: None,
            search: Reader::new("lvault-maintenance-search"),
            run: Reader::new("lvault-maintenance"),
            runner: Arc::new(maintenance::run),
        }
    }
}

impl Upkeep {
    // A question is about one vault. A routine under way or finished is kept: it happens anyway.
    pub(super) fn forget_question(&mut self) {
        if let Some(Job {
            phase: Phase::Searching | Phase::Asking { .. },
            ..
        }) = self.job
        {
            self.job = None;
            self.search = Reader::new(self.search.name);
        }
    }

    /// Drops a question or an answer no longer on screen; a routine under way is kept.
    pub(super) fn dismiss(&mut self) {
        if !matches!(
            self.job,
            Some(Job {
                phase: Phase::Running,
                ..
            })
        ) {
            self.job = None;
            self.search = Reader::new(self.search.name);
        }
    }

    pub(super) fn idle(&self) -> bool {
        !matches!(
            self.job,
            Some(Job {
                phase: Phase::Searching | Phase::Asking { .. } | Phase::Running,
                ..
            })
        )
    }

    // Whether a question is open about something other than what is named.
    pub(super) fn asks_about_other_than(&self, subject: Option<&str>) -> bool {
        matches!(
            &self.job,
            Some(job) if matches!(job.phase, Phase::Searching | Phase::Asking { .. })
                && job.subject.as_deref() != subject
        )
    }

    // Nothing is being looked for or run.
    #[cfg(test)]
    pub(super) fn settled(&self) -> bool {
        !matches!(
            self.job,
            Some(Job {
                phase: Phase::Searching | Phase::Running,
                ..
            })
        )
    }

    // A routine keeps going whichever screen or vault is shown. True when one just succeeded.
    pub(super) fn poll(&mut self, context: &egui::Context) -> bool {
        let found = self.search.poll(context);
        let ended = self.run.poll(context);
        let Some(job) = &mut self.job else {
            return false;
        };
        if let Some(found) = found {
            job.phase = match found.ok().flatten() {
                Some(program) => Phase::Asking {
                    program,
                    focus: true,
                },
                None => Phase::Done(Err(NO_PROGRAM.to_owned())),
            };
            context.request_repaint();
        }
        let succeeded = matches!(&ended, Some(Ok(Ok(outcome))) if outcome.code == Some(0));
        if let Some(ended) = ended {
            job.phase = Phase::Done(
                ended.unwrap_or_else(|_| Err("A tarefa terminou sem resposta.".to_owned())),
            );
            context.request_repaint();
        }
        succeeded
    }

    pub(super) fn completed_target(&self) -> Option<(PathBuf, String)> {
        let job = self.job.as_ref()?;
        let path = job.arguments.last()?.to_string_lossy().into_owned();
        Some((job.root.clone(), path))
    }

    pub(super) fn ask(
        &mut self,
        task: &'static Task,
        root: PathBuf,
        arguments: Vec<OsString>,
        subject: Option<String>,
        target: Option<String>,
        program: impl FnOnce() -> Option<PathBuf> + Send + 'static,
    ) {
        self.search.start(move || Ok(program()));
        let phase = if self.search.pending() {
            Phase::Searching
        } else {
            Phase::Done(Err("Não foi possível iniciar a tarefa.".to_owned()))
        };
        let warning = task.warning.or_else(|| {
            (task.command == "auto-takeout" && crate::settings::takeout_moves_sources(&root))
                .then_some(maintenance::TAKEOUT_MOVE_WARNING)
        });
        self.job = Some(Job {
            task,
            root,
            arguments,
            subject,
            target,
            warning,
            phase,
        });
    }

    // The question, progress or answer of the routine asked for.
    fn card(&mut self, ui: &mut egui::Ui, busy: bool) -> Option<Reply> {
        let job = self.job.as_mut()?;
        let subject = job.subject.as_deref();
        let mut reply = None;
        match &mut job.phase {
            Phase::Searching => announced(
                ui,
                &subject_heading(subject, "Procurando a linha de comando…"),
            ),
            Phase::Running => announced(
                ui,
                &subject_heading(subject, "Executando… Fechar a janela não interrompe."),
            ),
            Phase::Done(answer) => {
                render_outcome(ui, &subject_heading(subject, "Resultado"), answer, false)
            }
            Phase::Asking { program, focus } => {
                let short = job.task == &maintenance::DELETE_EMAIL;
                let question = if short {
                    "Excluir a cópia local deste e-mail?".to_owned()
                } else {
                    format!("Executar: {}?", job.task.label)
                };
                let target = if short { job.target.as_deref() } else { None };
                let accessible = match target {
                    Some(target) => format!("{question} {target}"),
                    None => question.clone(),
                };
                let confirm = if short {
                    "Excluir"
                } else {
                    confirm_label(job.task)
                };
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let response = ui.heading(&question);
                    response.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &accessible));
                    if short {
                        if let Some(target) = target {
                            ui.label(target);
                        }
                        if let Some(warning) = job.warning {
                            ui.label(warning);
                        }
                    } else {
                        if let Some(subject) = &job.subject {
                            ui.label(subject);
                        }
                        if let Some(warning) = job.warning {
                            ui.label(warning);
                        }
                        ui.label(format!("Cofre: {}", job.root.display()));
                        ui.label(format!("Programa: {}", program.display()));
                    }
                    ui.horizontal(|ui| {
                        let cancel = ui.button("Cancelar");
                        if std::mem::take(focus) {
                            cancel.request_focus();
                            cancel.scroll_to_me(None);
                        }
                        if cancel.clicked()
                            || ui.input(|input| input.key_pressed(egui::Key::Escape))
                        {
                            reply = Some(Reply::Cancel);
                        } else if ui.add_enabled(!busy, egui::Button::new(confirm)).clicked() {
                            reply = Some(Reply::Confirm(program.clone()));
                        }
                    });
                });
            }
        }
        reply
    }

    // `card`, acted upon.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, root: &Path, busy: bool) {
        if let Some(job) = &self.job
            && job.root != root
        {
            match &job.phase {
                Phase::Done(answer) => {
                    let heading = subject_heading(
                        job.subject.as_deref(),
                        &format!("{} em {}", job.task.label, job.root.display()),
                    );
                    render_outcome(ui, &heading, answer, true);
                }
                _ => announced(
                    ui,
                    &subject_heading(
                        job.subject.as_deref(),
                        "Há uma tarefa em andamento em outro cofre.",
                    ),
                ),
            }
            return;
        }
        let reply = self.card(ui, busy);
        self.answer(ui.ctx(), reply);
    }

    fn answer(&mut self, context: &egui::Context, reply: Option<Reply>) {
        match reply {
            Some(Reply::Confirm(program)) => self.start(program),
            Some(Reply::Cancel) => self.job = None,
            None => return,
        }
        context.request_repaint();
    }

    fn start(&mut self, program: PathBuf) {
        let Some(job) = &mut self.job else {
            return;
        };
        let runner = self.runner.clone();
        let (task, vault) = (job.task, job.root.clone());
        let arguments = job.arguments.clone();
        self.run.start(move || {
            let root = std::path::absolute(&vault).unwrap_or_else(|_| vault.clone());
            // Checked here: a backup may have started while the question was open.
            Ok(if backup_running(&root) {
                Err(BUSY.to_owned())
            } else {
                runner(&program, &root, task, &arguments)
            })
        });
        job.phase = if self.run.pending() {
            Phase::Running
        } else {
            Phase::Done(Err("Não foi possível iniciar a tarefa.".to_owned()))
        };
    }
}

fn subject_heading(subject: Option<&str>, heading: &str) -> String {
    subject.map_or_else(
        || heading.to_owned(),
        |subject| format!("{subject} — {heading}"),
    )
}

impl DesktopApp {
    pub(super) fn maintenance_content(&mut self, ui: &mut egui::Ui) {
        self.header(ui, "Manutenção");
        let Some(root) = self.dashboard_root.clone() else {
            message_card(ui, "Nenhum cofre aberto", "Abra um cofre para continuar.");
            return;
        };
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| self.maintenance_body(ui, root));
    }

    fn maintenance_body(&mut self, ui: &mut egui::Ui, root: PathBuf) {
        let program = self.program;
        let busy = self.busy;
        let mut asked = None;
        let mut reply = None;
        if busy {
            announced(ui, BUSY);
        }
        let idle = self.upkeep.idle();
        // Another vault's routine is named first, whichever row it came from.
        if let Some(job) = &self.upkeep.job
            && job.root != root
        {
            match &job.phase {
                Phase::Done(answer) => {
                    let heading = subject_heading(
                        job.subject.as_deref(),
                        &format!("{} em {}", job.task.label, job.root.display()),
                    );
                    render_outcome(ui, &heading, answer, true);
                }
                _ => announced(
                    ui,
                    &subject_heading(
                        job.subject.as_deref(),
                        "Há uma tarefa em andamento em outro cofre.",
                    ),
                ),
            }
        }
        let mut group = "";
        for task in &TASKS {
            if task.group != group {
                group = task.group;
                ui.add_space(16.0);
                let response = ui.heading(group);
                response.widget_info(|| WidgetInfo::labeled(Role::Heading, true, task.group));
            }
            ui.add_space(8.0);
            if ui
                .add_enabled(idle && !busy, egui::Button::new(task.label))
                .clicked()
            {
                asked = Some(task);
            }
            let here = |job: &Job| job.task == task && job.root == root;
            if self.upkeep.job.as_ref().is_some_and(here) {
                reply = self.upkeep.card(ui, busy);
            }
        }

        if let Some(task) = asked {
            self.upkeep.ask(task, root, Vec::new(), None, None, program);
            ui.ctx().request_repaint();
        } else {
            self.upkeep.answer(ui.ctx(), reply);
        }
    }
}

fn confirm_label(task: &Task) -> &'static str {
    if task.command == maintenance::DELETE.command {
        "Excluir definitivamente"
    } else {
        "Executar"
    }
}

fn render_outcome(
    ui: &mut egui::Ui,
    heading: &str,
    answer: &Result<Outcome, String>,
    show_heading: bool,
) {
    let outcome = match answer {
        Ok(outcome) => outcome,
        Err(error) => return announced(ui, &format!("{heading}: {error}")),
    };
    // The command line also exits with success when a run records item failures.
    match outcome.code {
        Some(0) => {}
        Some(code) => announced(
            ui,
            &format!("{heading}: terminou com erro (código {code})."),
        ),
        None => announced(
            ui,
            &format!("{heading}: terminou sem informar o resultado."),
        ),
    }
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        if show_heading {
            let response = ui.heading(heading);
            response.widget_info(|| WidgetInfo::labeled(Role::Heading, true, heading));
        }
        if !outcome.output.is_empty() {
            ui.add(egui::Label::new(egui::RichText::new(&outcome.output).monospace()).wrap());
        }
        ui.label(format!("Registro completo: {}", outcome.log.display()));
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use egui_kittest::{Harness, kittest::Queryable as _};

    use super::super::{DashboardState, Screen};
    use super::*;
    use crate::dashboard::DashboardData;

    type Calls = Arc<Mutex<Vec<&'static str>>>;

    fn app() -> (DesktopApp, Calls) {
        let calls = Calls::default();
        let seen = calls.clone();
        let mut app = DesktopApp {
            screen: Screen::Maintenance,
            dashboard_root: Some(PathBuf::from("C:/synthetic-vault")),
            dashboard: DashboardState::Loaded(DashboardData::default()),
            program: || Some(PathBuf::from("synthetic-localvault")),
            ..DesktopApp::default()
        };
        app.upkeep.runner = Arc::new(move |_, _, task, _| {
            seen.lock().expect("calls").push(task.command);
            Ok(Outcome {
                code: Some(1),
                output: "synthetic answer".to_owned(),
                log: PathBuf::from("synthetic.log"),
            })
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
            if !matches!(
                harness.state().upkeep.job,
                Some(Job {
                    phase: Phase::Searching | Phase::Running,
                    ..
                })
            ) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        harness.step();
        harness.step();
    }

    #[test]
    fn a_routine_runs_only_after_being_confirmed_and_its_failure_is_shown() {
        let (app, calls) = app();
        let mut harness = harness(app, 1160.0, 760.0, egui::Theme::Dark);
        harness.step();

        press(&mut harness, "Testar recuperação do cofre");
        harness.get_by_role_and_label(Role::Heading, "Executar: Testar recuperação do cofre?");
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Cancelar")
                .is_focused()
        );
        press(&mut harness, "Cancelar");
        assert!(calls.lock().expect("calls").is_empty());

        press(&mut harness, "Testar recuperação do cofre");
        press(&mut harness, "Executar");

        assert_eq!(*calls.lock().expect("calls"), ["recovery-drill"]);
        harness.get_by_role_and_label(Role::Status, "Resultado: terminou com erro (código 1).");
        harness.get_by_label("synthetic answer");
    }

    #[test]
    fn inbox_import_confirms_and_runs_ingest_all() {
        let (app, calls) = app();
        let mut harness = harness(app, 1160.0, 760.0, egui::Theme::Dark);
        harness.step();

        press(&mut harness, "Importar inbox");
        harness.get_by_role_and_label(Role::Heading, "Executar: Importar inbox?");
        assert!(calls.lock().expect("calls").is_empty());
        press(&mut harness, "Executar");

        assert_eq!(*calls.lock().expect("calls"), ["ingest-all"]);
    }

    #[test]
    fn a_maintenance_warning_appears_only_after_the_task_is_chosen() {
        let (app, _) = app();
        let mut harness = harness(app, 1160.0, 760.0, egui::Theme::Dark);
        harness.step();
        let warning = "Confira antes se os discos estão ligados.";

        assert!(harness.query_by_label(warning).is_none());
        assert!(
            harness
                .query_by_label("Remove do índice o que não está mais no disco.")
                .is_none()
        );
        press(&mut harness, "Limpar o índice de arquivos ausentes");

        harness.get_by_label(warning);
    }

    #[test]
    fn the_takeout_move_warning_appears_only_in_the_confirmation_when_zip_sources_move() {
        let root =
            std::env::temp_dir().join(format!("lvault-maintenance-takeout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).expect("create synthetic config folder");
        let config = root.join("config/config.yaml");
        let warning = "Move os ZIPs do Takeout das pastas de origem.";
        let (mut app, _) = app();
        app.dashboard_root = Some(root.clone());
        let mut harness = harness(app, 1160.0, 760.0, egui::Theme::Dark);
        harness.step();

        press(&mut harness, "Buscar Takeout nas fontes");
        assert!(harness.query_by_label(warning).is_none());
        press(&mut harness, "Cancelar");

        std::fs::write(&config, "safety:\n  never_delete_sources: true\n")
            .expect("write copy configuration");
        press(&mut harness, "Buscar Takeout nas fontes");
        assert!(harness.query_by_label(warning).is_none());
        press(&mut harness, "Cancelar");

        std::fs::write(&config, "safety:\n  never_delete_sources: false\n")
            .expect("write move configuration");
        assert!(harness.query_by_label(warning).is_none());
        press(&mut harness, "Copiar das fontes configuradas");
        assert!(harness.query_by_label(warning).is_none());
        press(&mut harness, "Cancelar");
        assert!(harness.query_by_label(warning).is_none());
        press(&mut harness, "Buscar Takeout nas fontes");
        harness.get_by_label(warning);
        press(&mut harness, "Cancelar");
        assert!(harness.query_by_label(warning).is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_successful_routine_does_not_show_a_normal_status() {
        let (mut app, _) = app();
        app.upkeep.runner = Arc::new(|_, _, _, _| {
            Ok(Outcome {
                code: Some(0),
                output: "synthetic answer".to_owned(),
                log: PathBuf::from("synthetic.log"),
            })
        });
        let mut harness = harness(app, 1160.0, 760.0, egui::Theme::Dark);
        harness.step();
        press(&mut harness, "Testar recuperação do cofre");
        press(&mut harness, "Executar");

        assert!(
            harness
                .query_by_label("Resultado: terminou. Confira a resposta abaixo.")
                .is_none()
        );
        harness.get_by_label("synthetic answer");
    }

    #[test]
    fn a_successful_routine_from_another_vault_keeps_its_name_and_root() {
        let (mut app, _) = app();
        app.upkeep.runner = Arc::new(|_, _, _, _| {
            Ok(Outcome {
                code: Some(0),
                output: "synthetic answer".to_owned(),
                log: PathBuf::from("synthetic.log"),
            })
        });
        let mut harness = harness(app, 1160.0, 760.0, egui::Theme::Dark);
        harness.step();
        press(&mut harness, "Testar recuperação do cofre");
        press(&mut harness, "Executar");

        let source = PathBuf::from("C:/synthetic-vault");
        let heading = format!("Testar recuperação do cofre em {}", source.display());
        harness
            .state_mut()
            .load_root(PathBuf::from("C:/another-vault"));
        harness.step();

        harness.get_by_role_and_label(Role::Heading, &heading);
        harness.get_by_label("synthetic answer");
    }

    #[test]
    fn another_vault_drops_an_open_question() {
        let (app, calls) = app();
        let mut harness = harness(app, 1160.0, 760.0, egui::Theme::Dark);
        harness.step();
        press(&mut harness, "Testar recuperação do cofre");

        harness
            .state_mut()
            .load_root(std::env::temp_dir().join("lvault-another-vault"));
        harness.step();
        harness.step();

        assert!(harness.state().upkeep.job.is_none());
        assert!(calls.lock().expect("calls").is_empty());
    }

    #[test]
    fn the_maintenance_screen_has_a_1280_pixel_render() {
        const ASK: &str = "Testar recuperação do cofre";
        let states: [(egui::Theme, &str, &[&str]); 4] = [
            (egui::Theme::Dark, "maintenance-dark", &[]),
            (egui::Theme::Light, "maintenance-confirm-light", &[ASK]),
            (
                egui::Theme::Light,
                "maintenance-running-light",
                &[ASK, "Executar"],
            ),
            (
                egui::Theme::Dark,
                "maintenance-result-dark",
                &[ASK, "Executar"],
            ),
        ];
        for (theme, name, presses) in states {
            for (width, height) in [(1280, 800), (900, 620)] {
                let (mut app, _) = app();
                // A running routine answers only when `finish` is dropped.
                let (finish, wait) = std::sync::mpsc::channel::<()>();
                let wait = Mutex::new(wait);
                let running = name.contains("running");
                app.upkeep.runner = Arc::new(move |_, _, _, _| {
                    if running {
                        let _ = wait.lock().expect("wait").recv();
                    }
                    Ok(Outcome {
                        code: Some(1),
                        output: "linha sintética longa da resposta da rotina ".repeat(12),
                        log: PathBuf::from("synthetic.log"),
                    })
                });
                let mut harness = harness(app, width as f32, height as f32, theme);
                harness.step();
                for button in presses {
                    press(&mut harness, button);
                }
                let status = match name {
                    "maintenance-running-light" => {
                        Some("Executando… Fechar a janela não interrompe.")
                    }
                    "maintenance-result-dark" => Some("Resultado: terminou com erro (código 1)."),
                    _ => None,
                };
                if let Some(status) = status {
                    let shown = harness.get_by_role_and_label(Role::Status, status);
                    assert!(shown.rect().right() <= width as f32);
                }
                // Every area stays reachable in the smallest window.
                let last = harness.get_by_role_and_label(Role::Button, "Configuração");
                assert!(last.rect().bottom() <= height as f32);

                let image = harness.render().expect("render the maintenance screen");
                assert_eq!(image.dimensions(), (width, height));
                if let Some(path) =
                    super::super::tests::evidence_path(&format!("{name}-{width}x{height}.png"))
                {
                    image.save(path).expect("save desktop screenshot evidence");
                }
                drop(finish);
            }
        }
    }
}
