//! The Data Clone screen uses the first-party provider's existing identity and worker checks.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{self, WidgetInfo, accesskit::Role};
use yaml_rust2::Yaml;

use super::{DesktopApp, NO_PROGRAM, announced, message_card};
use crate::maintenance::{self, Task};
use crate::yaml;

const STATUS_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Operation {
    Status,
    Preflight,
    Start,
    Cancel,
    RecoverVss,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LegacyOperation {
    Status,
    Check,
    Artifacts,
}

impl LegacyOperation {
    fn command(self) -> &'static str {
        match self {
            Self::Status => "disk-clone-status",
            Self::Check => "disk-clone-check",
            Self::Artifacts => "disk-clone-artifact-status",
        }
    }

    fn button(self) -> &'static str {
        match self {
            Self::Status => "Verificar estado",
            Self::Check => "Conferir discos",
            Self::Artifacts => "Verificar arquivos",
        }
    }

    fn busy(self) -> &'static str {
        match self {
            Self::Status => "Consultando o estado…",
            Self::Check => "Conferindo os discos…",
            Self::Artifacts => "Verificando os arquivos…",
        }
    }

    fn failure(self) -> &'static str {
        match self {
            Self::Status => "Não foi possível consultar o estado.",
            Self::Check => "Não foi possível conferir os discos.",
            Self::Artifacts => "Não foi possível verificar os arquivos.",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct LegacyReport {
    operation: LegacyOperation,
    rows: Vec<String>,
    enabled: bool,
}

struct LegacyPending {
    root: PathBuf,
    operation: LegacyOperation,
    receiver: Receiver<Result<LegacyReport, String>>,
    probe: bool,
}

type LegacyRunner =
    Arc<dyn Fn(&Path, &Path, LegacyOperation) -> Result<LegacyReport, String> + Send + Sync>;

#[derive(Clone, Debug, Eq, PartialEq)]
struct DiskRole {
    model: String,
    masked_serial: String,
    size_bytes: u64,
    is_system: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Progress {
    files: u64,
    expected_files: u64,
    bytes: u64,
    expected_bytes: u64,
    eta_seconds: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Status {
    state: String,
    phase: String,
    source: Option<DiskRole>,
    target: Option<DiskRole>,
    protected: Option<DiskRole>,
    progress: Progress,
    verified: Option<bool>,
    file_count: Option<u64>,
    logical_bytes: Option<u64>,
    exclusion_count: Option<u64>,
    target_damaged: bool,
    vss_recovery_required: bool,
}

impl Status {
    fn active(&self) -> bool {
        matches!(
            self.state.as_str(),
            "starting"
                | "precheck"
                | "snapshot"
                | "target_prepare"
                | "copy"
                | "verify"
                | "cleanup"
                | "cancelling"
        )
    }

    fn cancellable(&self) -> bool {
        self.active()
            && !matches!(self.phase.as_str(), "TARGET_PREPARE" | "CLEANUP")
            && self.state != "cancelling"
    }

    fn can_start(&self) -> bool {
        !self.target_damaged
            && !self.vss_recovery_required
            && (self.state == "ready"
                || (self.state == "complete" && self.verified == Some(true))
                || matches!(self.state.as_str(), "failed" | "blocked" | "cancelled"))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Preflight {
    ready: bool,
    blocker: String,
    source: Option<DiskRole>,
    target: Option<DiskRole>,
    protected: Option<DiskRole>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Answer {
    Status(Status),
    Preflight(Preflight),
}

type Runner =
    Arc<dyn Fn(&Path, &Path, Operation, Option<&str>) -> Result<Answer, String> + Send + Sync>;

struct Pending {
    root: PathBuf,
    operation: Operation,
    receiver: Receiver<Result<Answer, String>>,
}

pub(super) struct DataCloneView {
    status_root: Option<PathBuf>,
    status_error_root: Option<PathBuf>,
    status: Option<Status>,
    preflight: Option<Preflight>,
    pending: Vec<Pending>,
    error: Option<String>,
    confirm: bool,
    confirm_focus_done: bool,
    confirmation: String,
    last_poll: Instant,
    legacy_pending: Option<LegacyPending>,
    legacy_result: Option<LegacyReport>,
    legacy_error: Option<String>,
    legacy_enabled: bool,
    legacy_probed_root: Option<PathBuf>,
    legacy_runner: LegacyRunner,
    program: Option<fn() -> Option<PathBuf>>,
    runner: Runner,
}

impl Default for DataCloneView {
    fn default() -> Self {
        Self {
            status_root: None,
            status_error_root: None,
            status: None,
            preflight: None,
            pending: Vec::new(),
            error: None,
            confirm: false,
            confirm_focus_done: false,
            confirmation: String::new(),
            last_poll: Instant::now(),
            legacy_pending: None,
            legacy_result: None,
            legacy_error: None,
            legacy_enabled: false,
            legacy_probed_root: None,
            legacy_runner: Arc::new(run_legacy),
            program: None,
            runner: Arc::new(run),
        }
    }
}

impl DataCloneView {
    pub(super) fn busy(&self) -> bool {
        !self.pending.is_empty()
            || self.legacy_pending.is_some()
            || self.status.as_ref().is_some_and(Status::active)
    }

    pub(super) fn forget_question(&mut self) {
        self.confirm = false;
        self.confirm_focus_done = false;
        self.confirmation.clear();
    }

    pub(super) fn open(
        &mut self,
        root: &Path,
        program: fn() -> Option<PathBuf>,
        context: &egui::Context,
    ) {
        self.program = Some(program);
        if self.status_root.as_deref() != Some(root) {
            if self.busy() {
                return;
            }
            self.status_root = Some(root.to_owned());
            self.status_error_root = None;
            self.status = None;
            self.preflight = None;
            self.error = None;
            self.legacy_result = None;
            self.legacy_error = None;
            self.legacy_enabled = false;
            self.legacy_probed_root = None;
            self.forget_question();
        }
        if self.status.is_none()
            && self.pending.is_empty()
            && self.status_error_root.as_deref() != Some(root)
        {
            self.start(root.to_owned(), Operation::Status, String::new(), context);
        }
        if self.legacy_probed_root.as_deref() != Some(root) {
            self.legacy_probed_root = Some(root.to_owned());
            self.probe_legacy(root.to_owned(), context);
        }
    }

    pub(super) fn poll(&mut self, context: &egui::Context) {
        let mut completed_any = false;
        if let Some(pending) = self.legacy_pending.take() {
            match pending.receiver.try_recv() {
                Ok(result) => {
                    completed_any = true;
                    if pending.probe {
                        if let Ok(report) = result {
                            self.legacy_enabled = report.enabled;
                            self.legacy_result = None;
                            self.legacy_error = None;
                        }
                    } else {
                        match result {
                            Ok(report) => {
                                self.legacy_result = Some(report);
                                self.legacy_error = None;
                            }
                            Err(error) => {
                                self.legacy_result = None;
                                self.legacy_error = Some(error);
                            }
                        }
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    completed_any = true;
                    if !pending.probe {
                        self.legacy_result = None;
                        self.legacy_error = Some("A consulta terminou sem resposta.".to_owned());
                    }
                }
                Err(TryRecvError::Empty) => self.legacy_pending = Some(pending),
            }
        }
        let mut pending = std::mem::take(&mut self.pending);
        let mut remaining = Vec::with_capacity(pending.len());
        for item in pending.drain(..) {
            let result = match item.receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => {
                    Some(Err("A tarefa de clonagem terminou sem resposta.".to_owned()))
                }
                Err(TryRecvError::Empty) => None,
            };
            let Some(result) = result else {
                remaining.push(item);
                continue;
            };

            completed_any = true;
            self.error = None;
            if item.operation == Operation::Status {
                self.last_poll = Instant::now();
            }
            match result {
                Ok(Answer::Status(status)) => {
                    self.status_root = Some(item.root);
                    self.status = Some(status);
                    if item.operation == Operation::Status {
                        self.status_error_root = None;
                    } else {
                        self.preflight = None;
                    }
                }
                Ok(Answer::Preflight(preflight)) => {
                    self.status_root = Some(item.root);
                    self.preflight = Some(preflight);
                }
                Err(error) => {
                    if item.operation == Operation::Status {
                        self.status_error_root = Some(item.root);
                    }
                    self.error = Some(error);
                }
            }
        }
        self.pending = remaining;

        if completed_any {
            context.request_repaint();
        } else if !self.pending.is_empty() || self.legacy_pending.is_some() {
            context.request_repaint_after(Duration::from_millis(100));
        }

        let has_status_pending = self
            .pending
            .iter()
            .any(|pending| pending.operation == Operation::Status);
        let start_pending = self
            .pending
            .iter()
            .any(|pending| pending.operation == Operation::Start);
        if !has_status_pending
            && (start_pending || self.status.as_ref().is_some_and(Status::active))
            && self.last_poll.elapsed() >= STATUS_INTERVAL
            && let (Some(root), Some(program)) = (self.status_root.clone(), self.program)
        {
            self.program = Some(program);
            self.start(root, Operation::Status, String::new(), context);
        }
    }

    fn start(
        &mut self,
        root: PathBuf,
        operation: Operation,
        confirmation: String,
        context: &egui::Context,
    ) {
        let has_start_pending = self
            .pending
            .iter()
            .any(|pending| pending.operation == Operation::Start);
        let has_status_pending = self
            .pending
            .iter()
            .any(|pending| pending.operation == Operation::Status);
        let has_cancel_pending = self
            .pending
            .iter()
            .any(|pending| pending.operation == Operation::Cancel);
        let can_overlap = match operation {
            Operation::Status => {
                !has_status_pending
                    && self.pending.iter().all(|pending| {
                        matches!(pending.operation, Operation::Start | Operation::Cancel)
                    })
            }
            Operation::Cancel => {
                !has_cancel_pending
                    && (self.pending.is_empty()
                        || has_start_pending
                        || (has_status_pending && self.status.as_ref().is_some_and(Status::active)))
            }
            _ => self.pending.is_empty(),
        };
        if !can_overlap {
            return;
        }
        if operation == Operation::Status {
            self.status_error_root = None;
        }
        let Some(program) = self.program else {
            self.error = Some(NO_PROGRAM.to_owned());
            if operation == Operation::Status {
                self.status_error_root = Some(root);
            }
            return;
        };
        let runner = self.runner.clone();
        let worker_root = root.clone();
        let repaint = context.clone();
        let confirmation = (!confirmation.is_empty()).then_some(confirmation);
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("lvault-data-clone".to_owned())
            .spawn(move || {
                let result = program()
                    .ok_or_else(|| NO_PROGRAM.to_owned())
                    .and_then(|found| {
                        runner(&found, &worker_root, operation, confirmation.as_deref())
                    });
                let _ = sender.send(result);
                repaint.request_repaint();
            });
        match worker {
            Ok(_) => {
                self.pending.push(Pending {
                    root: root.clone(),
                    operation,
                    receiver,
                });
                self.status_root = Some(root.clone());
                if operation == Operation::Status {
                    self.last_poll = Instant::now();
                }
                self.error = None;
            }
            Err(_) => {
                self.error = Some("Não foi possível iniciar a tarefa de clonagem.".to_owned())
            }
        }
        if operation == Operation::Status
            && !self
                .pending
                .iter()
                .any(|pending| pending.operation == Operation::Status)
        {
            self.status_error_root = Some(root.clone());
        }
        if operation == Operation::Start {
            self.start(root, Operation::Status, String::new(), context);
        }
    }

    fn start_legacy(&mut self, root: PathBuf, operation: LegacyOperation, context: &egui::Context) {
        self.start_legacy_worker(root, operation, false, context);
    }

    fn probe_legacy(&mut self, root: PathBuf, context: &egui::Context) {
        if self.legacy_pending.is_some() {
            return;
        }
        if self.program.is_none() {
            return;
        }
        self.start_legacy_worker(root, LegacyOperation::Status, true, context);
    }

    fn start_legacy_worker(
        &mut self,
        root: PathBuf,
        operation: LegacyOperation,
        probe: bool,
        context: &egui::Context,
    ) {
        if self.legacy_pending.is_some() {
            return;
        }
        let Some(program) = self.program else {
            if !probe {
                self.legacy_result = None;
                self.legacy_error =
                    Some("Não foi possível encontrar a linha de comando do L-Vault.".to_owned());
            }
            return;
        };
        let runner = self.legacy_runner.clone();
        let worker_root = root.clone();
        let repaint = context.clone();
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("lvault-legacy-clone".to_owned())
            .spawn(move || {
                let result = program()
                    .ok_or_else(|| {
                        "Não foi possível encontrar a linha de comando do L-Vault.".to_owned()
                    })
                    .and_then(|found| runner(&found, &worker_root, operation));
                let _ = sender.send(result);
                repaint.request_repaint();
            });
        match worker {
            Ok(_) => {
                self.legacy_pending = Some(LegacyPending {
                    root,
                    operation,
                    receiver,
                    probe,
                });
                if !probe {
                    self.legacy_result = None;
                    self.legacy_error = None;
                }
            }
            Err(_) => {
                if !probe {
                    self.legacy_result = None;
                    self.legacy_error = Some("Não foi possível iniciar a consulta.".to_owned());
                }
            }
        }
    }

    fn show_legacy(
        &self,
        ui: &mut egui::Ui,
        waiting: bool,
        status_pending: bool,
    ) -> Option<LegacyOperation> {
        if !self.legacy_enabled {
            return None;
        }
        ui.add_space(16.0);
        let title = "Clone legado (opcional)";
        let heading = ui.heading(title);
        heading.widget_info(|| WidgetInfo::labeled(Role::Heading, true, title));
        let active = self.status.as_ref().is_some_and(Status::active);
        let enabled = !waiting && !status_pending && !active && self.legacy_pending.is_none();
        let mut chosen = None;
        ui.horizontal_wrapped(|ui| {
            for operation in [
                LegacyOperation::Status,
                LegacyOperation::Check,
                LegacyOperation::Artifacts,
            ] {
                if ui
                    .add_enabled(enabled, egui::Button::new(operation.button()))
                    .clicked()
                {
                    chosen = Some(operation);
                }
            }
        });
        if let Some(pending) = &self.legacy_pending {
            announced(ui, pending.operation.busy());
        }
        if let Some(error) = &self.legacy_error {
            announced(ui, error);
        }
        if let Some(report) = &self.legacy_result {
            let _ = report.operation;
            for row in &report.rows {
                announced(ui, row);
            }
        }
        chosen
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, root: &Path) {
        let mut check = false;
        let mut refresh = false;
        let mut cancel = false;
        let mut recover = false;
        let mut ask_start = false;
        let mut start = false;
        let start_pending = self
            .pending
            .iter()
            .any(|pending| pending.operation == Operation::Start);
        let status_pending = self
            .pending
            .iter()
            .any(|pending| pending.operation == Operation::Status);
        let cancel_pending = self
            .pending
            .iter()
            .any(|pending| pending.operation == Operation::Cancel);

        if self.pending.iter().any(|pending| pending.root != root) {
            announced(
                ui,
                "Há uma operação de clonagem em andamento. Acompanhe-a antes de trocar de cofre.",
            );
            return;
        }
        if let Some(pending) = &self.legacy_pending
            && pending.root != root
        {
            announced(
                ui,
                "Há uma operação do clone legado em andamento. Acompanhe-a antes de trocar de cofre.",
            );
            return;
        }
        if self.status_root.as_deref() != Some(root)
            && self.status.as_ref().is_some_and(Status::active)
        {
            announced(
                ui,
                "Há uma clonagem em andamento para outro cofre. O destino fica bloqueado até a operação terminar.",
            );
            return;
        }

        if let Some(error) = &self.error {
            announced(ui, error);
        }
        if start_pending {
            announced(ui, "Iniciando clonagem…");
            if cancel_pending {
                announced(ui, "Solicitando cancelamento…");
            }
        } else if let Some(status) = &self.status {
            let message = state_label(&status.state);
            if !matches!(status.state.as_str(), "ready" | "complete") {
                announced(ui, &message);
                ui.label(format!("Etapa: {}", phase_label(&status.phase)));
            }
            if status.progress.expected_files > 0 || status.progress.files > 0 {
                ui.label(format!(
                    "Arquivos: {} de {}",
                    status.progress.files, status.progress.expected_files
                ));
            }
            if status.progress.expected_bytes > 0 || status.progress.bytes > 0 {
                ui.label(format!(
                    "Dados: {} de {}",
                    human_bytes(status.progress.bytes),
                    human_bytes(status.progress.expected_bytes)
                ));
            }
            if status.progress.eta_seconds > 0 {
                ui.label(format!("Tempo estimado: {} s", status.progress.eta_seconds));
            }
            if status.target_damaged {
                announced(
                    ui,
                    "O destino pode conter uma clonagem parcial. Revise-o antes de tentar novamente.",
                );
            }
            if let Some(verified) = status.verified {
                if !verified {
                    announced(ui, "A verificação do resultado não passou.");
                }
            }
            if let Some(count) = status.file_count {
                ui.label(format!("Arquivos verificados: {count}"));
            }
            if let Some(bytes) = status.logical_bytes {
                ui.label(format!("Dados verificados: {}", human_bytes(bytes)));
            }
            if let Some(count) = status.exclusion_count
                && count > 0
            {
                ui.label(format!("Itens excluídos pela política: {count}"));
            }
        } else if status_pending {
            announced(ui, "Lendo o estado da clonagem…");
        }

        ui.add_space(12.0);
        if let Some(preflight) = &self.preflight {
            role_line(ui, "Origem", preflight.source.as_ref());
            role_line(ui, "Destino", preflight.target.as_ref());
            role_line(ui, "Disco protegido", preflight.protected.as_ref());
            if !preflight.ready {
                announced(
                    ui,
                    if preflight.blocker.is_empty() {
                        "O ambiente não passou pela verificação de prontidão."
                    } else {
                        preflight.blocker.as_str()
                    },
                );
            }
        }

        let waiting = self
            .pending
            .iter()
            .any(|pending| pending.operation != Operation::Status)
            || self.confirm;
        if ui
            .add_enabled(
                !waiting && !status_pending && self.legacy_pending.is_none(),
                egui::Button::new("Atualizar estado"),
            )
            .clicked()
        {
            refresh = true;
        }

        if self.status.as_ref().is_none_or(|status| !status.active()) {
            if ui
                .add_enabled(!waiting, egui::Button::new("Verificar discos"))
                .clicked()
            {
                check = true;
            }
            if self
                .preflight
                .as_ref()
                .is_some_and(|preflight| preflight.ready)
                && self.status.as_ref().is_some_and(Status::can_start)
                && ui
                    .add_enabled(!waiting, egui::Button::new("Preparar clonagem…"))
                    .clicked()
            {
                ask_start = true;
            }
        }
        let safe_to_cancel = start_pending
            || self
                .status
                .as_ref()
                .is_some_and(|status| status.cancellable() && !status.vss_recovery_required);
        if safe_to_cancel
            && (!waiting || start_pending)
            && !cancel_pending
            && ui.button("Cancelar clonagem").clicked()
        {
            cancel = true;
        }
        if let Some(status) = &self.status {
            if status.vss_recovery_required
                && ui
                    .add_enabled(!waiting, egui::Button::new("Recuperar limpeza VSS"))
                    .clicked()
            {
                recover = true;
            }
        }

        if ask_start {
            self.confirm = true;
            self.confirm_focus_done = false;
            self.confirmation.clear();
        }
        if self.confirm {
            self.confirmation_card(ui, root, &mut start);
        }
        let legacy_action = self.show_legacy(ui, waiting, status_pending);
        if refresh {
            self.start(root.to_owned(), Operation::Status, String::new(), ui.ctx());
            if self.legacy_pending.is_none() {
                self.legacy_probed_root = None;
            }
        } else if check {
            self.start(
                root.to_owned(),
                Operation::Preflight,
                String::new(),
                ui.ctx(),
            );
        } else if start {
            let confirmation = std::mem::take(&mut self.confirmation);
            self.confirm = false;
            self.confirm_focus_done = false;
            self.start(root.to_owned(), Operation::Start, confirmation, ui.ctx());
        } else if cancel {
            self.start(root.to_owned(), Operation::Cancel, String::new(), ui.ctx());
        } else if recover {
            self.start(
                root.to_owned(),
                Operation::RecoverVss,
                String::new(),
                ui.ctx(),
            );
        }
        if let Some(operation) = legacy_action {
            self.start_legacy(root.to_owned(), operation, ui.ctx());
        }
    }

    fn confirmation_card(&mut self, ui: &mut egui::Ui, root: &Path, start: &mut bool) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let heading = "Apagar o destino e iniciar a clonagem?";
            let response = ui.heading(heading);
            response.widget_info(|| WidgetInfo::labeled(Role::Heading, true, heading));
            ui.label(
                "Esta operação apaga o disco de destino. A clonagem de dados não cria um disco inicializável.",
            );
            if let Some(target) = self
                .preflight
                .as_ref()
                .and_then(|preflight| preflight.target.as_ref())
            {
                role_line(ui, "Destino que será apagado", Some(target));
            }
            ui.label(format!("Cofre vinculado: {}", root.display()));
            ui.label("Digite CLONE para autorizar. O provedor repete as verificações de identidade antes de alterar o destino.");
            let label = ui.label("Confirmação");
            ui.add(egui::TextEdit::singleline(&mut self.confirmation).hint_text("CLONE"))
                .labelled_by(label.id);
            ui.horizontal(|ui| {
                let cancel = ui.button("Cancelar");
                if !self.confirm_focus_done {
                    cancel.request_focus();
                    cancel.scroll_to_me(None);
                    self.confirm_focus_done = true;
                }
                if cancel.clicked() || ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                    self.confirm = false;
                    self.confirm_focus_done = false;
                    self.confirmation.clear();
                } else if ui
                    .add_enabled(
                        self.confirmation == "CLONE",
                        egui::Button::new("Iniciar clonagem"),
                    )
                    .clicked()
                {
                    *start = true;
                }
            });
        });
    }
}

impl DesktopApp {
    pub(super) fn data_clone_content(&mut self, ui: &mut egui::Ui) {
        let Some(root) = self.dashboard_root.clone() else {
            self.header(ui, "Clone de dados");
            message_card(ui, "Nenhum cofre aberto", "Abra um cofre para continuar.");
            return;
        };
        self.data_clone.open(&root, self.program, ui.ctx());
        self.header(ui, "Clone de dados");
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| self.data_clone.show(ui, &root));
    }
}

fn role_line(ui: &mut egui::Ui, label: &str, role: Option<&DiskRole>) {
    let Some(role) = role else {
        return;
    };
    let mut detail = role.model.clone();
    if !role.masked_serial.is_empty() {
        detail.push_str(&format!(" ({})", role.masked_serial));
    }
    if role.size_bytes > 0 {
        detail.push_str(&format!(", {}", human_bytes(role.size_bytes)));
    }
    if role.is_system {
        detail.push_str(", disco do sistema");
    }
    ui.label(format!("{label}: {detail}"));
}

fn state_label(state: &str) -> String {
    match state {
        "starting" => "Iniciando clonagem…".to_owned(),
        "ready" => "A clonagem não foi iniciada.".to_owned(),
        "precheck" => "Verificando identidades dos discos…".to_owned(),
        "snapshot" => "Preparando uma visão consistente da origem…".to_owned(),
        "target_prepare" => "Preparando o destino…".to_owned(),
        "copy" => "Copiando dados…".to_owned(),
        "verify" => "Verificando a cópia…".to_owned(),
        "cleanup" => "Limpando recursos da operação…".to_owned(),
        "cancelling" => "Cancelamento solicitado…".to_owned(),
        "complete" => "Clonagem concluída.".to_owned(),
        "blocked" => {
            "A operação foi bloqueada por uma verificação de segurança. Revise o estado local."
                .to_owned()
        }
        "failed" => {
            "A clonagem falhou. Revise o estado local antes de tentar novamente.".to_owned()
        }
        "partial" => {
            "O destino pode conter uma clonagem parcial. Revise antes de tentar novamente."
                .to_owned()
        }
        "cancelled" => "A clonagem foi cancelada; o destino pode estar parcial.".to_owned(),
        _ => "O estado da clonagem está indisponível.".to_owned(),
    }
}

fn phase_label(phase: &str) -> &str {
    match phase {
        "PRECHECK" => "verificação inicial",
        "SNAPSHOT" => "visão consistente da origem",
        "TARGET_PREPARE" => "preparo do destino",
        "COPY" => "cópia",
        "VERIFY" => "verificação",
        "CLEANUP" => "limpeza",
        "COMPLETE" => "concluída",
        _ => "indisponível",
    }
}

fn human_bytes(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if value < 1024.0 || unit == "TiB" {
            return format!("{value:.1} {unit}");
        }
        value /= 1024.0;
    }
    unreachable!()
}

fn run(
    program: &Path,
    root: &Path,
    operation: Operation,
    confirmation: Option<&str>,
) -> Result<Answer, String> {
    let command = match operation {
        Operation::Status => "data-clone-status",
        Operation::Preflight => "data-clone-preflight",
        Operation::Start => "data-clone-start",
        Operation::Cancel => "data-clone-cancel",
        Operation::RecoverVss => "data-clone-recover-vss",
    };
    let task = Task {
        group: "Clone de dados",
        label: "Operação do clone de dados",
        warning: None,
        command,
        flags: &[],
        rootless: false,
    };
    let mut arguments = Vec::<OsString>::new();
    if operation == Operation::Start {
        arguments.extend([
            "--confirmation".into(),
            confirmation.unwrap_or_default().into(),
        ]);
    }
    let outcome = maintenance::run(program, root, &task, &arguments)?;
    let value = json_value(&outcome.output)?;
    if outcome.code != Some(0) {
        return Err(value["error"]
            .as_str()
            .unwrap_or("Não foi possível concluir a solicitação de clonagem.")
            .to_owned());
    }
    match operation {
        Operation::Preflight => parse_preflight(value).map(Answer::Preflight),
        Operation::Status | Operation::Start | Operation::Cancel | Operation::RecoverVss => {
            parse_status(value).map(Answer::Status)
        }
    }
}

fn json_value(output: &str) -> Result<Yaml, String> {
    output
        .lines()
        .rev()
        .find_map(|line| yaml::load_json(line.trim()))
        .ok_or_else(|| "A resposta da clonagem não continha JSON válido.".to_owned())
}

fn parse_status(value: Yaml) -> Result<Status, String> {
    let progress = &value["progress"];
    let result = &value["result"];
    if let Some(error) = value["error"].as_str() {
        return Err(error.to_owned());
    }
    Ok(Status {
        state: value["state"].as_str().unwrap_or("unknown").to_owned(),
        phase: value["phase"].as_str().unwrap_or("PRECHECK").to_owned(),
        source: parse_role(&value["source"]),
        target: parse_role(&value["target"]),
        protected: parse_role(&value["protected"]),
        progress: Progress {
            files: integer(progress, "files"),
            expected_files: integer(progress, "expected_files"),
            bytes: integer(progress, "bytes"),
            expected_bytes: integer(progress, "expected_bytes"),
            eta_seconds: integer(progress, "eta_seconds"),
        },
        verified: {
            let terminal = matches!(
                value["state"].as_str(),
                Some("complete" | "failed" | "blocked" | "cancelled" | "partial")
            );
            let has_result = result["file_count"].as_i64().is_some()
                || result["logical_bytes"].as_i64().is_some()
                || result["verified"].as_bool() == Some(true);
            terminal
                .then(|| result["verified"].as_bool())
                .flatten()
                .filter(|_| has_result)
        },
        file_count: optional_integer(result, "file_count"),
        logical_bytes: optional_integer(result, "logical_bytes"),
        exclusion_count: optional_integer(result, "exclusion_count"),
        target_damaged: value["target_destroyed"].as_bool().unwrap_or(false),
        vss_recovery_required: value["vss_recovery_required"].as_bool().unwrap_or(false),
    })
}

fn parse_preflight(value: Yaml) -> Result<Preflight, String> {
    if let Some(error) = value["error"].as_str() {
        return Err(error.to_owned());
    }
    Ok(Preflight {
        ready: value["ready"].as_bool().unwrap_or(false),
        blocker: value["blocker"].as_str().unwrap_or("").to_owned(),
        source: parse_role(&value["source"]),
        target: parse_role(&value["target"]),
        protected: parse_role(&value["protected"]),
    })
}

fn parse_role(value: &Yaml) -> Option<DiskRole> {
    value.as_hash()?;
    Some(DiskRole {
        model: value["model"].as_str().unwrap_or("").to_owned(),
        masked_serial: value["masked_serial"].as_str().unwrap_or("").to_owned(),
        size_bytes: integer(value, "size_bytes"),
        is_system: value["is_system"].as_bool().unwrap_or(false),
    })
}

fn integer(value: &Yaml, key: &str) -> u64 {
    optional_integer(value, key).unwrap_or(0)
}

fn optional_integer(value: &Yaml, key: &str) -> Option<u64> {
    u64::try_from(value[key].as_i64()?).ok()
}

fn run_legacy(
    program: &Path,
    root: &Path,
    operation: LegacyOperation,
) -> Result<LegacyReport, String> {
    let output = if operation == LegacyOperation::Artifacts {
        crate::runner::run_capture_rootless(program, root, operation.command(), &[])
    } else {
        crate::runner::run_capture(program, root, operation.command(), &[])
    }
    .map_err(|_| operation.failure().to_owned())?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    match operation {
        LegacyOperation::Check => parse_legacy_check(&stdout),
        LegacyOperation::Status => {
            parse_legacy_status(&json_value(&stdout).map_err(|_| operation.failure().to_owned())?)
        }
        LegacyOperation::Artifacts => parse_legacy_artifacts(
            &json_value(&stdout).map_err(|_| operation.failure().to_owned())?,
        ),
    }
}

fn legacy_state_label(state: &str) -> &'static str {
    match state {
        "blocked_configuration" => "desativado por configuração",
        "offline_boot_not_configured" => "inicialização offline não configurada",
        "awaiting_offline_boot" => "aguardando inicialização offline manual",
        "offline_simulation_completed" => "simulada; nenhum clone executado",
        "offline_clone_structurally_verified" => "estrutura verificada; inicialização não testada",
        "offline_runtime_unavailable" => "ambiente offline indisponível",
        "offline_runtime_static_validation_passed" => {
            "imagem e árvore vinculadas; execução não habilitada"
        }
        "offline_runtime_synthetic_validation_passed" => "teste sintético; execução real bloqueada",
        "offline_runtime_virtual_validation_passed" => "validação virtual; hardware não testado",
        "offline_return_channel_ready" => "retorno virtual pronto; clone não executado",
        "offline_runtime_blocked" => "ambiente offline bloqueado; nenhuma execução",
        "preflight" => "verificação inicial",
        "countdown" => "aguardando confirmação",
        "sampling_activity" => "medindo a atividade da origem",
        "cloning" => "copiando dados",
        "verifying" => "verificando a cópia",
        "returning_target_offline" => "afastando o destino",
        "success" => "cópia concluída; inicialização não testada",
        "deferred" => "adiada",
        "error" => "erro; revise o estado local",
        "failed_provider" | "failed_verification" | "failed_offline_cleanup" => {
            "falhou; revise o estado local"
        }
        "blocked_provider" | "blocked_identity" | "blocked_protected_path" | "blocked_size" => {
            "bloqueada por verificação de segurança"
        }
        "re_enrollment_required" => "reinscrição obrigatória",
        "cancelled_before_start" | "cancelled" => "cancelada antes de começar",
        "interrupted" => "interrompida",
        "offline_job_ready" => "trabalho offline pronto; clone não executado",
        "offline_job_preparing" => "preparando o trabalho offline",
        "offline_job_expired" => "trabalho offline expirado",
        "offline_identity_blocked" => "identidade dos discos bloqueada",
        "offline_execution_disabled" => "execução offline desativada",
        "offline_result_pending" => "aguardando resultado offline",
        "offline_result_received" => "resultado offline recebido",
        "offline_verification_failed" => "verificação offline falhou",
        state if state.starts_with("skipped_") => "adiada",
        "none" | "" => "sem registro",
        _ => "situação indisponível",
    }
}

fn legacy_enrollment_label(value: &str) -> &'static str {
    match value {
        "valido" | "válido" => "válida",
        "ausente" | "nao inscrito" => "ausente",
        "reinscricao obrigatoria" | "reinscrição obrigatória" => "reinscrição obrigatória",
        other if other.starts_with("bloqueado") => "bloqueada",
        _ => "indisponível",
    }
}

fn legacy_runtime_label(state: &str) -> &'static str {
    match state {
        "offline_runtime_blocked" => "bloqueado; nenhuma execução",
        "offline_runtime_static_validation_passed" => {
            "imagem e árvore vinculadas; execução não habilitada"
        }
        "offline_runtime_synthetic_validation_passed" => "teste sintético; execução real bloqueada",
        "offline_runtime_virtual_validation_passed" => "validação virtual; hardware não testado",
        "offline_return_channel_ready" => "retorno virtual pronto; clone não executado",
        _ => "indisponível",
    }
}

fn parse_legacy_status(value: &Yaml) -> Result<LegacyReport, String> {
    if value.as_hash().is_none() {
        return Err("A resposta do estado legado não foi reconhecida.".to_owned());
    }
    let runtime_state = value["offline_runtime"]["state"].as_str().unwrap_or("");
    let enabled = value["enabled"].as_bool().unwrap_or(false);
    let rows = vec![
        format!(
            "Clone legado: {}",
            legacy_state_label(value["current_state"].as_str().unwrap_or(""))
        ),
        format!(
            "Inscrição dos discos: {}",
            legacy_enrollment_label(value["enrollment"].as_str().unwrap_or(""))
        ),
        format!("Ambiente offline: {}", legacy_runtime_label(runtime_state)),
    ];
    Ok(LegacyReport {
        operation: LegacyOperation::Status,
        rows,
        enabled,
    })
}

fn parse_legacy_check(output: &str) -> Result<LegacyReport, String> {
    let state = output
        .lines()
        .find_map(|line| line.trim().strip_prefix("State: "))
        .map(|value| value.trim().to_owned())
        .ok_or_else(|| "A verificação dos discos legados não informou um estado.".to_owned())?;
    let row = match state.as_str() {
        "preflight" => "Verificação dos discos legados: sem impedimentos.",
        "blocked_configuration" => "Verificação dos discos legados: bloqueada pela configuração.",
        "blocked_identity" => {
            "Verificação dos discos legados: os discos não conferem com os inscritos."
        }
        "blocked_protected_path" => {
            "Verificação dos discos legados: o destino contém pasta protegida do cofre."
        }
        "blocked_size" => "Verificação dos discos legados: o destino é menor que a origem.",
        "blocked_provider" => {
            "Verificação dos discos legados: o provedor não aceita a configuração atual."
        }
        "skipped_outside_window" => "Verificação dos discos legados: fora do horário permitido.",
        "skipped_no_interactive_session" => {
            "Verificação dos discos legados: sem sessão interativa desbloqueada."
        }
        "skipped_not_due" => "Verificação dos discos legados: ainda não é hora de uma nova cópia.",
        "skipped_target_missing" => {
            "Verificação dos discos legados: o destino inscrito não foi encontrado."
        }
        "skipped_high_source_activity" => "Verificação dos discos legados: a origem está em uso.",
        "skipped_window_expired_before_start" => {
            "Verificação dos discos legados: o horário permitido terminou antes de começar."
        }
        "re_enrollment_required" => {
            "Verificação dos discos legados: os discos precisam ser inscritos novamente."
        }
        "offline_identity_blocked" => {
            "Verificação dos discos legados: identidade dos discos bloqueada."
        }
        "offline_execution_disabled" => {
            "Verificação dos discos legados: execução offline desativada."
        }
        _ => "Verificação dos discos legados: situação indisponível.",
    };
    Ok(LegacyReport {
        operation: LegacyOperation::Check,
        rows: vec![row.to_owned()],
        enabled: false,
    })
}

fn parse_legacy_artifacts(value: &Yaml) -> Result<LegacyReport, String> {
    if value["state"].as_str() != Some("artifact_cache_status") {
        return Err("A resposta dos arquivos legados não foi reconhecida.".to_owned());
    }
    let artifacts = value["artifacts"]
        .as_vec()
        .ok_or_else(|| "A resposta dos arquivos legados não continha a lista.".to_owned())?;
    let mut rows = Vec::new();
    for item in artifacts {
        let Some(filename) = item["filename"].as_str() else {
            continue;
        };
        let Some(label) = legacy_artifact_label(filename) else {
            continue;
        };
        if item["present"].as_bool() == Some(true) {
            rows.push(format!(
                "{label}: presente, {}",
                human_file_size(optional_integer(item, "size").unwrap_or(0))
            ));
        } else {
            rows.push(format!("{label}: ausente"));
        }
    }
    Ok(LegacyReport {
        operation: LegacyOperation::Artifacts,
        rows,
        enabled: false,
    })
}

fn legacy_artifact_label(filename: &str) -> Option<&'static str> {
    if filename.ends_with(".iso") {
        return Some("Imagem oficial");
    }
    match filename {
        "CHECKSUMS.TXT" => Some("Lista de verificação"),
        "CHECKSUMS.TXT.gpg" => Some("Assinatura da lista"),
        "drbl-clonezilla-public.asc" => Some("Chave pública"),
        "drbl-clonezilla-public.gpg" => Some("Chave pública instalada"),
        _ => None,
    }
}

fn human_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    for unit in ["KiB", "MiB", "GiB", "TiB"] {
        value /= 1024.0;
        if value < 1024.0 || unit == "TiB" {
            return format!("{value:.1} {unit}");
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use egui_kittest::{
        Harness,
        kittest::{NodeT as _, Queryable as _},
    };

    use super::*;
    use crate::dashboard::DashboardData;

    type Calls = Arc<Mutex<Vec<Operation>>>;

    fn role(model: &str) -> DiskRole {
        DiskRole {
            model: model.to_owned(),
            masked_serial: "****0000".to_owned(),
            size_bytes: 1_000_000_000,
            is_system: false,
        }
    }

    fn status(state: &str, phase: &str) -> Status {
        Status {
            state: state.to_owned(),
            phase: phase.to_owned(),
            source: Some(role("synthetic-source")),
            target: Some(role("synthetic-target")),
            protected: Some(role("synthetic-protected")),
            progress: Progress::default(),
            verified: None,
            file_count: None,
            logical_bytes: None,
            exclusion_count: None,
            target_damaged: false,
            vss_recovery_required: false,
        }
    }

    fn preflight() -> Preflight {
        Preflight {
            ready: true,
            blocker: String::new(),
            source: Some(role("synthetic-source")),
            target: Some(role("synthetic-target")),
            protected: Some(role("synthetic-protected")),
        }
    }

    fn app() -> (DesktopApp, Calls) {
        let root = PathBuf::from("C:/synthetic-vault");
        let calls = Calls::default();
        let seen = calls.clone();
        let mut app = DesktopApp {
            screen: super::super::Screen::DataClone,
            dashboard_root: Some(root.clone()),
            dashboard: super::super::DashboardState::Loaded(DashboardData::default()),
            program: || Some(PathBuf::from("synthetic-localvault")),
            ..DesktopApp::default()
        };
        app.data_clone.status_root = Some(root);
        app.data_clone.status = Some(status("ready", "PRECHECK"));
        app.data_clone.preflight = Some(preflight());
        app.data_clone.runner = Arc::new(move |_, _, operation, _| {
            seen.lock().expect("calls").push(operation);
            match operation {
                Operation::Preflight => Ok(Answer::Preflight(preflight())),
                _ => Ok(Answer::Status(status("precheck", "PRECHECK"))),
            }
        });
        app.data_clone.legacy_runner = Arc::new(|_, _, operation| {
            Ok(LegacyReport {
                operation,
                rows: Vec::new(),
                enabled: false,
            })
        });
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

    fn settle_legacy_probe(harness: &mut Harness<'_, DesktopApp>) {
        harness.step();
        for _ in 0..500 {
            if harness.state().data_clone.legacy_probed_root.is_some()
                && harness.state().data_clone.legacy_pending.is_none()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
            harness.step();
        }
        harness.step();
    }

    fn click(harness: &mut Harness<'_, DesktopApp>, label: &str) {
        harness.get_by_role_and_label(Role::Button, label).click();
        for _ in 0..500 {
            harness.step();
            if harness.state().data_clone.pending.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        harness.step();
    }

    #[test]
    fn clone_start_requires_ready_disks_and_the_typed_confirmation() {
        let (app, calls) = app();
        let mut harness = harness(app, 900.0, 620.0);
        harness.step();
        let warning = "Esta operação apaga o disco de destino. A clonagem de dados não cria um disco inicializável.";
        assert!(harness.query_by_label(warning).is_none());

        harness
            .get_by_role_and_label(Role::Button, "Preparar clonagem…")
            .click();
        harness.step();
        harness.get_by_label(warning);
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Cancelar")
                .is_focused()
        );
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Iniciar clonagem")
                .accesskit_node()
                .is_disabled()
        );
        assert!(calls.lock().expect("calls").is_empty());

        harness.state_mut().data_clone.confirmation = "CLONE".to_owned();
        harness.step();
        assert!(
            !harness
                .get_by_role_and_label(Role::Button, "Iniciar clonagem")
                .accesskit_node()
                .is_disabled()
        );
        click(&mut harness, "Cancelar");
        assert!(calls.lock().expect("calls").is_empty());
    }

    #[test]
    fn a_completed_clone_does_not_show_normal_success_statuses() {
        let (mut app, _) = app();
        let mut complete = status("complete", "COMPLETE");
        complete.verified = Some(true);
        app.data_clone.status = Some(complete);
        let mut harness = harness(app, 900.0, 620.0);
        harness.step();

        assert!(harness.query_by_label("Clonagem concluída.").is_none());
        assert!(harness.query_by_label("Etapa: concluída").is_none());
        assert!(
            harness
                .query_by_label("A verificação do resultado passou.")
                .is_none()
        );
    }

    #[test]
    fn explicit_confirmation_uses_the_provider_start_operation() {
        let (app, calls) = app();
        let mut harness = harness(app, 900.0, 620.0);
        harness.step();
        harness
            .get_by_role_and_label(Role::Button, "Preparar clonagem…")
            .click();
        harness.step();
        harness.state_mut().data_clone.confirmation = "CLONE".to_owned();
        harness.step();
        click(&mut harness, "Iniciar clonagem");

        let calls = calls.lock().expect("calls");
        assert!(calls.contains(&Operation::Start));
        assert!(calls.contains(&Operation::Status));
    }

    #[test]
    fn cancellation_uses_the_provider_only_before_target_preparation() {
        let (mut app, calls) = app();
        app.data_clone.preflight = None;
        app.data_clone.status = Some(status("copy", "COPY"));
        let mut harness = harness(app, 900.0, 620.0);
        harness.step();
        click(&mut harness, "Cancelar clonagem");
        assert_eq!(
            calls.lock().expect("calls").as_slice(),
            &[Operation::Cancel]
        );

        let mut blocked = status("target_prepare", "TARGET_PREPARE");
        assert!(!blocked.cancellable());
        blocked.phase = "CLEANUP".to_owned();
        assert!(!blocked.cancellable());
    }

    #[test]
    fn vss_recovery_is_only_offered_when_the_provider_requires_it() {
        let (mut app, calls) = app();
        app.data_clone.status = Some(Status {
            vss_recovery_required: true,
            ..status("failed", "CLEANUP")
        });
        let mut harness = harness(app, 900.0, 620.0);
        harness.step();
        click(&mut harness, "Recuperar limpeza VSS");

        assert_eq!(
            calls.lock().expect("calls").as_slice(),
            &[Operation::RecoverVss]
        );
    }

    #[test]
    fn partial_or_unverified_clone_results_cannot_be_restarted() {
        assert!(!status("partial", "COPY").can_start());

        let mut damaged = status("failed", "COPY");
        damaged.target_damaged = true;
        assert!(!damaged.can_start());

        let mut needs_cleanup = status("failed", "CLEANUP");
        needs_cleanup.vss_recovery_required = true;
        assert!(!needs_cleanup.can_start());

        assert!(!status("complete", "COMPLETE").can_start());
        let mut verified = status("complete", "COMPLETE");
        verified.verified = Some(true);
        assert!(verified.can_start());
    }

    #[test]
    fn transient_status_error_does_not_stop_polling_an_active_clone() {
        let (mut app, calls) = app();
        app.data_clone.status = Some(status("copy", "COPY"));
        app.data_clone.last_poll = Instant::now() - STATUS_INTERVAL;
        let seen = calls.clone();
        let fail_first_status = Arc::new(Mutex::new(true));
        let first = fail_first_status.clone();
        app.data_clone.runner = Arc::new(move |_, _, operation, _| {
            seen.lock().expect("calls").push(operation);
            if operation == Operation::Status {
                let mut first = first.lock().expect("first status");
                if *first {
                    *first = false;
                    return Err("temporary status read failure".to_owned());
                }
            }
            Ok(Answer::Status(status("copy", "COPY")))
        });
        let mut harness = harness(app, 900.0, 620.0);
        harness.step();

        for _ in 0..500 {
            harness.step();
            if harness.state().data_clone.pending.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            calls.lock().expect("calls").as_slice(),
            &[Operation::Status]
        );
        assert!(harness.state().data_clone.error.is_some());

        harness.state_mut().data_clone.last_poll = Instant::now() - STATUS_INTERVAL;
        harness.step();
        for _ in 0..500 {
            harness.step();
            if harness.state().data_clone.pending.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        assert_eq!(
            calls.lock().expect("calls").as_slice(),
            &[Operation::Status, Operation::Status]
        );
        assert!(
            harness
                .state()
                .data_clone
                .status
                .as_ref()
                .is_some_and(Status::active)
        );
        assert!(harness.state().data_clone.error.is_none());
    }

    #[test]
    fn failed_initial_status_read_waits_for_an_explicit_refresh() {
        let (mut app, calls) = app();
        app.data_clone.status = None;
        app.data_clone.preflight = None;
        let seen = calls.clone();
        app.data_clone.runner = Arc::new(move |_, _, operation, _| {
            seen.lock().expect("calls").push(operation);
            Err("status unavailable".to_owned())
        });
        let mut harness = harness(app, 900.0, 620.0);
        harness.step();

        for _ in 0..500 {
            harness.step();
            if harness.state().data_clone.pending.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        for _ in 0..20 {
            harness.step();
        }
        assert_eq!(
            calls.lock().expect("calls").as_slice(),
            &[Operation::Status]
        );

        click(&mut harness, "Atualizar estado");
        assert_eq!(
            calls.lock().expect("calls").as_slice(),
            &[Operation::Status, Operation::Status]
        );
    }

    #[test]
    fn refreshing_clone_status_rechecks_legacy_configuration() {
        let (mut app, _) = app();
        let enabled = Arc::new(Mutex::new(false));
        let current_enabled = enabled.clone();
        let probes = Arc::new(Mutex::new(0));
        let probe_count = probes.clone();
        app.data_clone.legacy_probed_root = Some(PathBuf::from("C:/synthetic-vault"));
        app.data_clone.legacy_runner = Arc::new(move |_, _, operation| {
            *probe_count.lock().expect("probe count") += 1;
            Ok(LegacyReport {
                operation,
                rows: Vec::new(),
                enabled: *current_enabled.lock().expect("legacy setting"),
            })
        });
        let mut harness = harness(app, 900.0, 620.0);
        harness.step();
        assert!(harness.query_by_label("Clone legado (opcional)").is_none());

        *enabled.lock().expect("legacy setting") = true;
        click(&mut harness, "Atualizar estado");
        settle_legacy_probe(&mut harness);

        harness.get_by_role_and_label(Role::Heading, "Clone legado (opcional)");
        assert_eq!(*probes.lock().expect("probe count"), 1);
    }

    #[test]
    fn starting_clone_stays_announced_and_can_be_cancelled_while_start_is_pending() {
        let (mut app, calls) = app();
        let seen = calls.clone();
        let (started, started_receiver) = mpsc::channel();
        let (release, release_receiver) = mpsc::channel();
        let release_receiver = Arc::new(Mutex::new(release_receiver));
        app.data_clone.runner = Arc::new(move |_, _, operation, _| {
            seen.lock().expect("calls").push(operation);
            match operation {
                Operation::Start => {
                    let _ = started.send(());
                    let _ = release_receiver
                        .lock()
                        .expect("release receiver")
                        .recv_timeout(Duration::from_secs(2));
                    Ok(Answer::Status(status("starting", "PRECHECK")))
                }
                Operation::Status => Ok(Answer::Status(status("starting", "PRECHECK"))),
                Operation::Cancel => Ok(Answer::Status(status("cancelling", "PRECHECK"))),
                _ => Ok(Answer::Status(status("ready", "PRECHECK"))),
            }
        });
        let mut harness = harness(app, 900.0, 620.0);
        harness.step();
        harness
            .get_by_role_and_label(Role::Button, "Preparar clonagem…")
            .click();
        harness.step();
        harness.state_mut().data_clone.confirmation = "CLONE".to_owned();
        harness.step();
        harness
            .get_by_role_and_label(Role::Button, "Iniciar clonagem")
            .click();
        harness.step();
        started_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("start operation began");

        for _ in 0..500 {
            harness.step();
            if harness
                .state()
                .data_clone
                .status
                .as_ref()
                .is_some_and(|value| value.state == "starting")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        harness.get_by_label("Iniciando clonagem…");
        assert!(
            !harness
                .get_by_role_and_label(Role::Button, "Cancelar clonagem")
                .accesskit_node()
                .is_disabled()
        );
        harness
            .get_by_role_and_label(Role::Button, "Cancelar clonagem")
            .click();
        for _ in 0..500 {
            harness.step();
            if calls.lock().expect("calls").contains(&Operation::Cancel)
                && !harness
                    .state()
                    .data_clone
                    .pending
                    .iter()
                    .any(|pending| pending.operation == Operation::Cancel)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(calls.lock().expect("calls").contains(&Operation::Cancel));
        let _ = release.send(());
        for _ in 0..500 {
            harness.step();
            if harness.state().data_clone.pending.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(harness.state().data_clone.pending.is_empty());
    }

    #[test]
    fn status_only_reports_verification_for_a_terminal_result() {
        let ready = parse_status(
            yaml::load_json(
                r#"{"state":"ready","phase":"PRECHECK","source":null,"target":null,"protected":null,"progress":{},"result":{"verified":false,"file_count":null,"logical_bytes":null,"exclusion_count":0},"target_destroyed":false,"vss_recovery_required":false}"#,
            )
            .expect("real ready-status JSON"),
        )
        .expect("ready status");
        assert_eq!(ready.verified, None);

        let complete = parse_status(
            yaml::load_json(
                r#"{"state":"complete","phase":"COMPLETE","progress":{},"result":{"verified":true,"file_count":4,"logical_bytes":1024,"exclusion_count":0}}"#,
            )
            .expect("terminal status JSON"),
        )
        .expect("complete status");
        assert_eq!(complete.verified, Some(true));
    }

    #[test]
    fn cancelled_status_with_destroyed_target_cannot_be_restarted() {
        let cancelled = parse_status(
            yaml::load_json(
                r#"{"state":"cancelled","phase":"COPY","progress":{},"result":{"verified":false,"file_count":1,"logical_bytes":100,"exclusion_count":0},"target_destroyed":true,"vss_recovery_required":false}"#,
            )
            .expect("cancelled status JSON"),
        )
        .expect("cancelled status");
        assert!(cancelled.target_damaged);
        assert!(!cancelled.can_start());
    }

    fn click_legacy(harness: &mut Harness<'_, DesktopApp>, label: &str) {
        settle_legacy_probe(harness);
        harness.get_by_role_and_label(Role::Button, label).click();
        for _ in 0..500 {
            harness.step();
            if harness.state().data_clone.legacy_pending.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        harness.step();
    }

    fn legacy_status_report() -> LegacyReport {
        parse_legacy_status(
            &yaml::load_json(
                r#"{"enabled":false,"provider":"auto","provider_blocker":"A clonagem esta desativada por configuracao; status e simulacao permanecem disponiveis.","enrollment":"ausente","current_state":"blocked_configuration","current_state_label":"desativado por configuracao","offline_physical_boot_tested":false,"offline_real_execution_enabled":false,"offline_runtime":{"state":"offline_runtime_blocked","blockers":["official_iso_missing","official_checksum_verifier_missing_or_ambiguous"]}}"#,
            )
            .expect("legacy status JSON"),
        )
        .expect("legacy status report")
    }

    #[test]
    fn legacy_status_reports_plain_state_without_technical_codes_or_paths() {
        let report = legacy_status_report();
        assert_eq!(report.operation, LegacyOperation::Status);
        assert!(!report.enabled);
        assert_eq!(
            report.rows,
            vec![
                "Clone legado: desativado por configuração".to_owned(),
                "Inscrição dos discos: ausente".to_owned(),
                "Ambiente offline: bloqueado; nenhuma execução".to_owned(),
            ]
        );
        for filler in ["Execução real:", "Inicialização física testada:"] {
            assert!(!report.rows.join("\n").contains(filler));
        }
        let text = report.rows.join("\n");
        for raw in [
            "blocked_configuration",
            "offline_runtime",
            "official_iso_missing",
            "provider_blocker",
            "C:/",
        ] {
            assert!(!text.contains(raw), "{raw} leaked: {text}");
        }

        let enabled = parse_legacy_status(
            &yaml::load_json(
                r#"{"enabled":true,"enrollment":"valido","current_state":"offline_boot_not_configured","offline_physical_boot_tested":false,"offline_real_execution_enabled":false,"offline_runtime":{"state":"offline_runtime_static_validation_passed"}}"#,
            )
            .expect("enabled legacy status JSON"),
        )
        .expect("enabled legacy status report");
        assert!(enabled.enabled);
        assert_eq!(
            enabled.rows,
            vec![
                "Clone legado: inicialização offline não configurada".to_owned(),
                "Inscrição dos discos: válida".to_owned(),
                "Ambiente offline: imagem e árvore vinculadas; execução não habilitada".to_owned(),
            ]
        );
        for filler in ["Execução real:", "Inicialização física testada:"] {
            assert!(!enabled.rows.join("\n").contains(filler));
        }

        let reenroll = parse_legacy_status(
            &yaml::load_json(
                r#"{"enabled":true,"enrollment":"reinscricao obrigatoria","current_state":"blocked_configuration","offline_physical_boot_tested":false,"offline_real_execution_enabled":false,"offline_runtime":{"state":"offline_runtime_blocked"}}"#,
            )
            .expect("reenrollment legacy status JSON"),
        )
        .expect("reenrollment legacy status report");
        assert_eq!(
            reenroll.rows[1],
            "Inscrição dos discos: reinscrição obrigatória"
        );
        assert!(!reenroll.rows.join("\n").contains("indisponível"));
    }

    #[test]
    fn legacy_check_maps_the_state_without_showing_raw_reasons_or_details() {
        let report = parse_legacy_check(
            "State: blocked_identity\nReason: O disco de origem inscrito nao e o atual disco de sistema.\n{\"start_window\":{\"path\":\"C:/private\"}}\n",
        )
        .expect("legacy check text");
        assert_eq!(report.operation, LegacyOperation::Check);
        assert_eq!(
            report.rows,
            vec![
                "Verificação dos discos legados: os discos não conferem com os inscritos."
                    .to_owned()
            ]
        );
        let text = report.rows.join("\n");
        for raw in ["blocked_identity", "C:/private", "start_window"] {
            assert!(!text.contains(raw), "{raw} leaked: {text}");
        }

        let ready = parse_legacy_check(
            "State: preflight\nReason: Todas as validacoes nao destrutivas passaram.\n",
        )
        .expect("ready legacy check text");
        assert_eq!(
            ready.rows,
            vec!["Verificação dos discos legados: sem impedimentos.".to_owned()]
        );
        assert!(parse_legacy_check("").is_err());
    }

    #[test]
    fn legacy_artifacts_hide_filenames_and_show_presence_and_size() {
        let report = parse_legacy_artifacts(
            &yaml::load_json(
                r#"{"state":"artifact_cache_status","artifacts":[{"filename":"clonezilla-live-3.3.3-15-amd64.iso","present":true,"size":461373440},{"filename":"CHECKSUMS.TXT","present":true,"size":146},{"filename":"CHECKSUMS.TXT.gpg","present":false,"size":0},{"filename":"drbl-clonezilla-public.asc","present":false,"size":0},{"filename":"drbl-clonezilla-public.gpg","present":false,"size":0}]}"#,
            )
            .expect("artifact status JSON"),
        )
        .expect("artifact status report");
        assert_eq!(report.operation, LegacyOperation::Artifacts);
        assert_eq!(
            report.rows,
            vec![
                "Imagem oficial: presente, 440.0 MiB".to_owned(),
                "Lista de verificação: presente, 146 B".to_owned(),
                "Assinatura da lista: ausente".to_owned(),
                "Chave pública: ausente".to_owned(),
                "Chave pública instalada: ausente".to_owned(),
            ]
        );
        let text = report.rows.join("\n");
        for raw in ["clonezilla", "CHECKSUMS", "drbl", ".iso", ".gpg"] {
            assert!(!text.contains(raw), "{raw} leaked: {text}");
        }
        assert!(
            parse_legacy_artifacts(
                &yaml::load_json(r#"{"state":"artifact_cache_status"}"#).expect("empty JSON")
            )
            .is_err()
        );
    }

    #[test]
    fn legacy_actions_only_use_safe_commands_and_safe_button_labels() {
        assert_eq!(LegacyOperation::Status.command(), "disk-clone-status");
        assert_eq!(LegacyOperation::Check.command(), "disk-clone-check");
        assert_eq!(
            LegacyOperation::Artifacts.command(),
            "disk-clone-artifact-status"
        );
        assert_eq!(LegacyOperation::Status.button(), "Verificar estado");
        assert_eq!(LegacyOperation::Check.button(), "Conferir discos");
        assert_eq!(LegacyOperation::Artifacts.button(), "Verificar arquivos");
        for operation in [
            LegacyOperation::Status,
            LegacyOperation::Check,
            LegacyOperation::Artifacts,
        ] {
            assert!(!operation.button().to_lowercase().contains("legado"));
        }
    }

    #[test]
    fn legacy_section_is_hidden_when_disabled_by_configuration() {
        let (mut app, _) = app();
        app.data_clone.legacy_runner = Arc::new(|_, _, operation| {
            Ok(LegacyReport {
                operation,
                rows: vec!["Inscrição dos discos: válida".to_owned()],
                enabled: false,
            })
        });
        let mut harness = harness(app, 900.0, 620.0);
        settle_legacy_probe(&mut harness);
        assert!(harness.query_by_label("Clone legado (opcional)").is_none());
        assert!(
            harness
                .query_by_label("Inscrição dos discos: válida")
                .is_none()
        );
        for label in ["Verificar estado", "Conferir discos", "Verificar arquivos"] {
            assert!(harness.query_by_label(label).is_none());
        }
    }

    #[test]
    fn enabled_legacy_section_has_no_filler_and_only_working_actions() {
        let (mut app, _) = app();
        let calls: Arc<Mutex<Vec<LegacyOperation>>> = Arc::default();
        let seen = calls.clone();
        app.data_clone.legacy_runner = Arc::new(move |_, _, operation| {
            seen.lock().expect("legacy calls").push(operation);
            Ok(LegacyReport {
                operation,
                rows: match operation {
                    LegacyOperation::Check => {
                        vec!["Verificação dos discos legados: sem impedimentos.".to_owned()]
                    }
                    LegacyOperation::Artifacts => {
                        vec!["Imagem oficial: presente, 440.0 MiB".to_owned()]
                    }
                    LegacyOperation::Status => vec!["Inscrição dos discos: válida".to_owned()],
                },
                enabled: true,
            })
        });
        let mut harness = harness(app, 900.0, 620.0);
        settle_legacy_probe(&mut harness);
        harness.get_by_role_and_label(Role::Heading, "Clone legado (opcional)");
        assert!(
            harness
                .query_by_label(
                    "Inicialização offline não configurada; nenhum clone real é executado."
                )
                .is_none()
        );
        for label in ["Verificar estado", "Conferir discos", "Verificar arquivos"] {
            harness.get_by_role_and_label(Role::Button, label);
        }
        for label in [
            "Verificar estado legado",
            "Verificar discos legados",
            "Verificar execução legada",
            "Simular cópia legada",
            "Validar retorno virtual",
            "Verificar arquivos legados",
            "Verificar execução",
            "Simular cópia",
            "Iniciar clone legado",
            "Executar clone legado",
        ] {
            assert!(harness.query_by_label(label).is_none(), "{label} shown");
        }
        assert!(
            harness
                .query_by_label("Inscrição dos discos: válida")
                .is_none()
        );
        assert_eq!(
            calls.lock().expect("legacy calls").as_slice(),
            &[LegacyOperation::Status]
        );

        click_legacy(&mut harness, "Conferir discos");
        assert_eq!(
            calls.lock().expect("legacy calls").as_slice(),
            &[LegacyOperation::Status, LegacyOperation::Check]
        );
        harness.get_by_role_and_label(
            Role::Status,
            "Verificação dos discos legados: sem impedimentos.",
        );

        click_legacy(&mut harness, "Verificar arquivos");
        assert_eq!(
            calls.lock().expect("legacy calls").as_slice(),
            &[
                LegacyOperation::Status,
                LegacyOperation::Check,
                LegacyOperation::Artifacts
            ]
        );
        harness.get_by_role_and_label(Role::Status, "Imagem oficial: presente, 440.0 MiB");
        assert!(
            harness
                .query_by_label("Verificação dos discos legados: sem impedimentos.")
                .is_none()
        );
    }

    #[test]
    fn legacy_action_results_show_failures_and_absent_items() {
        let (mut app, _) = app();
        app.data_clone.legacy_enabled = true;
        app.data_clone.legacy_probed_root = Some(PathBuf::from("C:/synthetic-vault"));
        app.data_clone.legacy_runner = Arc::new(|_, _, operation| {
            match operation {
                LegacyOperation::Status => parse_legacy_status(
                    &yaml::load_json(
                        r#"{"enabled":true,"enrollment":"ausente","current_state":"offline_boot_not_configured","offline_physical_boot_tested":false,"offline_real_execution_enabled":false,"offline_runtime":{"state":"offline_runtime_blocked"}}"#,
                    )
                    .expect("status JSON"),
                ),
                LegacyOperation::Check => parse_legacy_check(
                    "State: blocked_identity\nReason: O disco de origem inscrito nao e o atual disco de sistema.\n",
                ),
                LegacyOperation::Artifacts => parse_legacy_artifacts(
                    &yaml::load_json(
                        r#"{"state":"artifact_cache_status","artifacts":[{"filename":"clonezilla-live-3.3.3-15-amd64.iso","present":false,"size":0},{"filename":"CHECKSUMS.TXT.gpg","present":false,"size":0}]}"#,
                    )
                    .expect("artifact JSON"),
                ),
            }
        });
        let mut harness = harness(app, 900.0, 620.0);
        harness.step();
        click_legacy(&mut harness, "Verificar estado");
        harness.get_by_role_and_label(Role::Status, "Inscrição dos discos: ausente");
        assert!(
            harness
                .query_by_label("Execução real: não habilitada")
                .is_none()
        );
        assert!(
            harness
                .query_by_label("Inicialização física testada: não")
                .is_none()
        );

        click_legacy(&mut harness, "Conferir discos");
        harness.get_by_role_and_label(
            Role::Status,
            "Verificação dos discos legados: os discos não conferem com os inscritos.",
        );

        click_legacy(&mut harness, "Verificar arquivos");
        harness.get_by_role_and_label(Role::Status, "Imagem oficial: ausente");
        harness.get_by_role_and_label(Role::Status, "Assinatura da lista: ausente");
    }

    #[test]
    fn switching_vault_clears_the_previous_legacy_result_and_error() {
        let (mut app, _) = app();
        app.data_clone.legacy_enabled = true;
        app.data_clone.legacy_probed_root = Some(PathBuf::from("C:/synthetic-vault"));
        app.data_clone.legacy_result = Some(LegacyReport {
            operation: LegacyOperation::Status,
            rows: vec!["Inscrição dos discos: válida".to_owned()],
            enabled: true,
        });
        app.data_clone.legacy_error = Some("Erro antigo".to_owned());

        app.data_clone.open(
            Path::new("C:/outro-cofre"),
            || None,
            &egui::Context::default(),
        );

        assert!(app.data_clone.legacy_result.is_none());
        assert!(app.data_clone.legacy_error.is_none());
        assert!(!app.data_clone.legacy_enabled);
    }

    #[test]
    fn legacy_operation_shows_loading_and_disables_repeat_until_done() {
        let (mut app, _) = app();
        let (started, started_receiver) = mpsc::channel();
        let (release, release_receiver) = mpsc::channel();
        let release_receiver = Arc::new(Mutex::new(release_receiver));
        app.data_clone.legacy_runner = Arc::new(move |_, _, operation| {
            if operation == LegacyOperation::Status {
                return Ok(LegacyReport {
                    operation,
                    rows: Vec::new(),
                    enabled: true,
                });
            }
            let _ = started.send(operation);
            let _ = release_receiver
                .lock()
                .expect("release receiver")
                .recv_timeout(Duration::from_secs(2));
            Ok(LegacyReport {
                operation,
                rows: vec!["Imagem oficial: presente, 2.0 MiB".to_owned()],
                enabled: true,
            })
        });
        let mut harness = harness(app, 900.0, 620.0);
        settle_legacy_probe(&mut harness);
        harness
            .get_by_role_and_label(Role::Button, "Verificar arquivos")
            .click();
        harness.step();
        started_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("legacy operation began");
        for _ in 0..500 {
            harness.step();
            if harness.state().data_clone.legacy_pending.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        harness.get_by_label("Verificando os arquivos…");
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Verificar arquivos")
                .accesskit_node()
                .is_disabled()
        );
        assert!(
            harness
                .get_by_role_and_label(Role::Button, "Conferir discos")
                .accesskit_node()
                .is_disabled()
        );
        let _ = release.send(());
        for _ in 0..500 {
            harness.step();
            if harness.state().data_clone.legacy_pending.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        harness.step();
        harness.get_by_label("Imagem oficial: presente, 2.0 MiB");
        assert!(harness.query_by_label("Verificando os arquivos…").is_none());
    }

    #[test]
    fn legacy_failure_replaces_the_old_result_with_a_plain_error() {
        let (mut app, _) = app();
        app.data_clone.legacy_enabled = true;
        app.data_clone.legacy_probed_root = Some(PathBuf::from("C:/synthetic-vault"));
        app.data_clone.legacy_result = Some(LegacyReport {
            operation: LegacyOperation::Status,
            rows: vec!["Resultado antigo".to_owned()],
            enabled: true,
        });
        app.data_clone.legacy_runner = Arc::new(|_, _, operation| match operation {
            LegacyOperation::Status => Ok(LegacyReport {
                operation,
                rows: Vec::new(),
                enabled: true,
            }),
            _ => Err("Não foi possível verificar os arquivos.".to_owned()),
        });
        let mut harness = harness(app, 900.0, 620.0);
        harness.step();
        harness.get_by_label("Resultado antigo");
        click_legacy(&mut harness, "Verificar arquivos");
        harness.get_by_label("Não foi possível verificar os arquivos.");
        assert!(harness.query_by_label("Resultado antigo").is_none());
    }

    #[test]
    fn a_legacy_clone_section_has_a_1280_pixel_render() {
        for (width, height) in [(1280_u16, 800_u16), (900, 620)] {
            let (mut app, _) = app();
            app.data_clone.legacy_runner = Arc::new(|_, _, operation| {
                Ok(LegacyReport {
                    operation,
                    rows: Vec::new(),
                    enabled: true,
                })
            });
            let mut harness = harness(app, f32::from(width), f32::from(height));
            settle_legacy_probe(&mut harness);
            let nav = harness.get_by_role_and_label(Role::Button, "Configuração");
            assert!(nav.rect().bottom() <= f32::from(height), "{:?}", nav.rect());
            harness.get_by_role_and_label(Role::Heading, "Clone legado (opcional)");
            for label in ["Verificar estado", "Conferir discos", "Verificar arquivos"] {
                harness.get_by_role_and_label(Role::Button, label);
            }
            assert!(
                harness
                    .query_by_label(
                        "Inicialização offline não configurada; nenhum clone real é executado."
                    )
                    .is_none()
            );
            let image = harness.render().expect("render the legacy clone section");
            assert_eq!(image.dimensions(), (width.into(), height.into()));
            if let Some(path) = super::super::tests::evidence_path(&format!(
                "legacy-clone-enabled-dark-{width}x{height}.png"
            )) {
                image.save(path).expect("save desktop screenshot evidence");
            }
        }
    }

    #[test]
    fn clone_without_legacy_section_has_a_1280_pixel_render() {
        for (width, height) in [(1280_u16, 800_u16), (900, 620)] {
            let (app, _) = app();
            let mut harness = harness(app, f32::from(width), f32::from(height));
            settle_legacy_probe(&mut harness);
            let nav = harness.get_by_role_and_label(Role::Button, "Configuração");
            assert!(nav.rect().bottom() <= f32::from(height), "{:?}", nav.rect());
            assert!(harness.query_by_label("Clone legado (opcional)").is_none());
            for label in ["Verificar estado", "Conferir discos", "Verificar arquivos"] {
                assert!(harness.query_by_label(label).is_none(), "{label} shown");
            }
            let image = harness.render().expect("render the default clone screen");
            assert_eq!(image.dimensions(), (width.into(), height.into()));
            if let Some(path) = super::super::tests::evidence_path(&format!(
                "legacy-clone-disabled-dark-{width}x{height}.png"
            )) {
                image.save(path).expect("save desktop screenshot evidence");
            }
        }
    }

    #[test]
    fn a_clone_screen_has_a_1280_pixel_render() {
        for (width, height) in [(1280_u16, 800_u16), (900, 620)] {
            let (mut app, _) = app();
            app.data_clone.confirm = true;
            let mut harness = harness(app, f32::from(width), f32::from(height));
            settle_legacy_probe(&mut harness);
            let nav = harness.get_by_role_and_label(Role::Button, "Configuração");
            assert!(nav.rect().bottom() <= f32::from(height), "{:?}", nav.rect());
            harness.get_by_label("Destino: synthetic-target (****0000), 953.7 MiB");
            assert!(
                harness
                    .get_by_role_and_label(Role::Button, "Iniciar clonagem")
                    .accesskit_node()
                    .is_disabled()
            );
            let image = harness.render().expect("render the Data Clone screen");
            assert_eq!(image.dimensions(), (width.into(), height.into()));
            if let Some(path) =
                super::super::tests::evidence_path(&format!("data-clone-dark-{width}x{height}.png"))
            {
                image.save(path).expect("save desktop screenshot evidence");
            }
        }
    }
}
