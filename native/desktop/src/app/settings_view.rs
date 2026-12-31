//! Configuration editing keeps credential contents outside the desktop UI and process arguments.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{self, WidgetInfo, accesskit::Role};

use super::{Reader, announced, heading, message_card, render_settings};
use crate::dashboard::DashboardError;
use crate::oauth::{self, OAuthDraft};
use crate::runner;
use crate::settings::{SOURCE_LIMIT, SettingsData, SettingsDraft, TASK_LIMIT};

type OAuthRunner = Arc<dyn Fn(&Path, &Path, &OAuthDraft) -> Result<(), String> + Send + Sync>;

pub(super) struct SettingsView {
    draft: Option<SettingsDraft>,
    password_open: bool,
    pub(super) password: String,
    password_confirmation: String,
    oauth_open: bool,
    pub(super) oauth: OAuthDraft,
    pub(super) oauth_runner: OAuthRunner,
    config_save: Reader<()>,
    password_save: Reader<()>,
    pub(super) oauth_save: Reader<()>,
    notice: Option<(&'static str, bool)>,
}

impl Default for SettingsView {
    fn default() -> Self {
        Self {
            draft: None,
            password_open: false,
            password: String::new(),
            password_confirmation: String::new(),
            oauth_open: false,
            oauth: OAuthDraft::default(),
            oauth_runner: Arc::new(oauth::write_gmail_oauth),
            config_save: Reader::new("lvault-settings-write"),
            password_save: Reader::new("lvault-settings-password"),
            oauth_save: Reader::new("lvault-oauth-write"),
            notice: None,
        }
    }
}

impl SettingsView {
    /// Drops secrets typed on the screen without touching an open configuration draft.
    pub(super) fn lock_secrets(&mut self) {
        self.password_open = false;
        self.password.clear();
        self.password_confirmation.clear();
        self.oauth_open = false;
        self.oauth = OAuthDraft::default();
        self.notice = None;
    }

    pub(super) fn forget(&mut self) {
        self.draft = None;
        self.lock_secrets();
        self.config_save = Reader::new(self.config_save.name);
        self.password_save = Reader::new(self.password_save.name);
        self.oauth_save = Reader::new(self.oauth_save.name);
    }

    pub(super) fn poll(&mut self, context: &egui::Context) -> bool {
        let mut refresh = false;
        if let Some(result) = self.config_save.poll(context) {
            if result.is_ok() {
                self.draft = None;
                self.notice = Some(("Configurações salvas.", true));
                refresh = true;
            } else {
                self.notice = Some(("Não foi possível salvar as configurações.", false));
            }
        }
        if let Some(result) = self.password_save.poll(context) {
            self.password.clear();
            self.password_confirmation.clear();
            if result.is_ok() {
                self.password_open = false;
                self.notice = Some((
                    "Senha alterada. As sessões do painel web foram invalidadas.",
                    true,
                ));
                refresh = true;
            } else {
                self.notice = Some(("Não foi possível salvar a senha.", false));
            }
        }
        if let Some(result) = self.oauth_save.poll(context) {
            if result.is_ok() {
                self.oauth_open = false;
                self.oauth = OAuthDraft::default();
                self.notice = Some(("Credenciais OAuth do Gmail salvas.", true));
                refresh = true;
            } else {
                self.oauth.client_secret.clear();
                self.notice = Some((
                    "Não foi possível salvar as credenciais OAuth do Gmail.",
                    false,
                ));
            }
        }
        refresh
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        root: Option<&Path>,
        settings: Option<&SettingsData>,
        program: fn() -> Option<PathBuf>,
    ) {
        let Some(root) = root else {
            message_card(ui, "Nenhum cofre aberto", "Abra um cofre para continuar.");
            return;
        };
        let Some(settings) = settings else {
            message_card(
                ui,
                "Configuração indisponível",
                "Não foi possível ler a pasta do cofre.",
            );
            return;
        };
        let mut open_editor = false;
        let mut open_password = false;
        let mut open_oauth = false;
        let busy =
            self.config_save.pending() || self.password_save.pending() || self.oauth_save.pending();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    settings.config.is_some() && !busy,
                    egui::Button::new("Editar configuração"),
                )
                .clicked()
            {
                open_editor = true;
            }
            if ui
                .add_enabled(
                    !busy && !self.oauth_open,
                    egui::Button::new("Alterar senha"),
                )
                .clicked()
            {
                open_password = true;
            }
            if ui
                .add_enabled(
                    settings.config.is_some()
                        && self.draft.is_none()
                        && !busy
                        && !self.password_open,
                    egui::Button::new("Configurar OAuth do Gmail"),
                )
                .clicked()
            {
                open_oauth = true;
            }
        });
        if open_editor {
            if let Some(config) = settings.config.as_ref() {
                self.draft = Some(SettingsDraft::from_config(config, root));
                self.oauth_open = false;
                self.oauth = OAuthDraft::default();
                self.notice = None;
            }
        }
        if open_password {
            self.password.clear();
            self.password_confirmation.clear();
            self.password_open = true;
            self.notice = None;
        }
        if open_oauth {
            self.draft = None;
            self.oauth = OAuthDraft::default();
            self.oauth_open = true;
            self.notice = None;
        }

        if self.config_save.pending() {
            announced(ui, "Salvando configurações…");
        }
        if self.password_save.pending() {
            announced(ui, "Salvando senha…");
        }
        if self.oauth_save.pending() {
            announced(ui, "Salvando credenciais OAuth…");
        }
        if let Some((message, success)) = self.notice {
            let response = ui.label(message);
            response.widget_info(|| WidgetInfo::labeled(Role::Status, true, message));
            if success {
                ui.add_space(4.0);
            }
        }

        let mut save_password = false;
        let mut cancel_password = false;
        if self.password_open {
            password_form(ui, &mut self.password, &mut self.password_confirmation);
            ui.horizontal(|ui| {
                save_password = ui
                    .add_enabled(
                        !self.password_save.pending() && !self.password.is_empty(),
                        egui::Button::new("Salvar senha"),
                    )
                    .clicked();
                cancel_password = ui
                    .add_enabled(
                        !self.password_save.pending(),
                        egui::Button::new("Cancelar senha"),
                    )
                    .clicked();
            });
        }

        let mut save_draft = None;
        let mut cancel_draft = false;
        if let Some(draft) = self.draft.as_mut() {
            let mut save = false;
            ui.horizontal(|ui| {
                save = ui
                    .add_enabled(!busy, egui::Button::new("Salvar configurações"))
                    .clicked();
                cancel_draft = ui
                    .add_enabled(!busy, egui::Button::new("Cancelar edição"))
                    .clicked();
            });
            egui::ScrollArea::vertical()
                .id_salt("settings-editor")
                .auto_shrink([false, false])
                .show(ui, |ui| edit_form(ui, draft, root));
            if save {
                save_draft = Some(draft.clone());
            }
        } else if !self.oauth_open {
            render_settings(ui, settings);
        }
        if let Some(draft) = save_draft {
            self.start_config_save(root.to_path_buf(), draft, program);
        } else if cancel_draft {
            self.draft = None;
            self.notice = None;
        }

        let mut save_oauth = false;
        let mut cancel_oauth = false;
        if self.oauth_open {
            egui::ScrollArea::vertical()
                .id_salt("settings-oauth")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    oauth_form(ui, &mut self.oauth);
                    ui.horizontal(|ui| {
                        save_oauth = ui
                            .add_enabled(
                                !self.oauth_save.pending() && self.oauth.problem().is_none(),
                                egui::Button::new("Salvar credenciais OAuth"),
                            )
                            .clicked();
                        cancel_oauth = ui
                            .add_enabled(
                                !self.oauth_save.pending(),
                                egui::Button::new("Cancelar OAuth"),
                            )
                            .clicked();
                    });
                    if let Some(problem) = self.oauth.problem() {
                        announced(ui, problem);
                    }
                });
        }
        if save_oauth {
            self.start_oauth_save(root.to_path_buf(), program);
        } else if cancel_oauth {
            self.oauth = OAuthDraft::default();
            self.oauth_open = false;
            self.notice = None;
        }

        if save_password {
            self.start_password_save(root.to_path_buf(), program);
        } else if cancel_password {
            self.password.clear();
            self.password_confirmation.clear();
            self.password_open = false;
            self.notice = None;
        }
    }

    fn start_oauth_save(&mut self, root: PathBuf, program: fn() -> Option<PathBuf>) {
        if let Some(problem) = self.oauth.problem() {
            self.notice = Some((problem, false));
            return;
        }
        let draft = self.oauth.clone();
        let runner = self.oauth_runner.clone();
        self.notice = None;
        self.oauth_save.start(move || {
            let program = program().ok_or(DashboardError::RootUnavailable)?;
            let root = std::path::absolute(&root).unwrap_or(root);
            runner(&program, &root, &draft).map_err(|_| DashboardError::IndexUnreadable)
        });
    }

    fn start_config_save(
        &mut self,
        root: PathBuf,
        draft: SettingsDraft,
        program: fn() -> Option<PathBuf>,
    ) {
        let input = match draft.to_json() {
            Ok(input) => input,
            Err(error) => {
                self.notice = Some((error, false));
                return;
            }
        };
        self.notice = None;
        self.config_save
            .start(move || run_cli_input(program, &root, "settings-write", &[], input.as_bytes()));
    }

    fn start_password_save(&mut self, root: PathBuf, program: fn() -> Option<PathBuf>) {
        if self.password != self.password_confirmation {
            self.notice = Some(("As senhas não conferem.", false));
            return;
        }
        let mut input = std::mem::take(&mut self.password);
        input.push('\n');
        self.password_confirmation.clear();
        self.notice = None;
        self.password_save.start(move || {
            let result = run_cli_input(
                program,
                &root,
                "auth-set-password",
                &[OsString::from("--password-stdin")],
                input.as_bytes(),
            );
            input.clear();
            result
        });
    }
}

fn run_cli_input(
    program: fn() -> Option<PathBuf>,
    root: &Path,
    command: &str,
    options: &[OsString],
    input: &[u8],
) -> Result<(), DashboardError> {
    let program = program().ok_or(DashboardError::RootUnavailable)?;
    let output = runner::run_capture_stdin(&program, root, command, options, input)
        .map_err(|_| DashboardError::IndexUnreadable)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(DashboardError::IndexUnreadable)
    }
}

fn edit_form(ui: &mut egui::Ui, draft: &mut SettingsDraft, root: &Path) {
    heading(ui, "Rede do painel web");
    text_field(ui, "Endereço do painel", &mut draft.host, false);
    text_field(ui, "Porta", &mut draft.port, false);
    ui.checkbox(&mut draft.tls_enabled, "Habilitar TLS");
    ui.checkbox(&mut draft.allow_lan, "Permitir acesso pela rede local");
    file_path_field(
        ui,
        "Certificado TLS",
        &mut draft.tls_certfile,
        root,
        &["pem", "crt"],
    );
    file_path_field(
        ui,
        "Chave TLS",
        &mut draft.tls_keyfile,
        root,
        &["pem", "key"],
    );

    ui.add_space(16.0);
    heading(ui, "Gmail");
    ui.checkbox(&mut draft.gmail_api_enabled, "Habilitar API do Gmail");
    ui.label("O conteúdo dos arquivos de credenciais e token nunca é lido nesta tela.");
    file_path_field(
        ui,
        "Arquivo de credenciais Gmail",
        &mut draft.gmail_credentials_file,
        root,
        &["json"],
    );
    file_path_field(
        ui,
        "Arquivo de token Gmail",
        &mut draft.gmail_token_file,
        root,
        &["json"],
    );

    ui.add_space(16.0);
    heading(ui, "Fontes do Takeout");
    ui.checkbox(
        &mut draft.source_sync_enabled,
        "Sincronizar fontes automaticamente",
    );
    let can_change_source_count = draft.more_sources == 0;
    let mut remove_source = None;
    for index in 0..draft.sources.len() {
        ui.horizontal(|ui| {
            let label = ui.label(format!("Fonte {}", index + 1));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if can_change_source_count && ui.button("Remover").clicked() {
                    remove_source = Some(index);
                }
                if ui.button("Selecionar pasta").clicked()
                    && let Some(path) = rfd::FileDialog::new().set_directory(root).pick_folder()
                {
                    draft.sources[index] = path.display().to_string();
                }
                ui.add_sized(
                    [ui.available_width(), ui.spacing().interact_size.y],
                    egui::TextEdit::singleline(&mut draft.sources[index]),
                )
                .labelled_by(label.id);
            });
        });
        if remove_source.is_some() {
            break;
        }
    }
    if let Some(index) = remove_source {
        draft.sources.remove(index);
    }
    if draft.more_sources > 0 {
        ui.label(format!(
            "Mais {} fonte(s) são preservadas; a lista só pode ser editada sem adicionar ou remover.",
            draft.more_sources
        ));
    } else if draft.sources.len() < SOURCE_LIMIT && ui.button("Adicionar fonte").clicked() {
        draft.sources.push(String::new());
    }

    ui.add_space(16.0);
    heading(ui, "Agendamento");
    for task in &mut draft.tasks {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.checkbox(&mut task.enabled, format!("Habilitar {}", task.name));
            text_field(ui, &format!("Nome: {}", task.name), &mut task.name, false);
            let label = ui.label(format!("Frequência: {}", task.name));
            egui::ComboBox::from_id_salt(("settings-frequency", task.key.as_str()))
                .selected_text(task.frequency.clone())
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut task.frequency, "daily".to_owned(), "daily");
                    ui.selectable_value(&mut task.frequency, "weekly".to_owned(), "weekly");
                })
                .response
                .labelled_by(label.id);
            text_field(
                ui,
                &format!("Horário: {}", task.name),
                &mut task.time,
                false,
            );
            if task.frequency == "weekly" {
                text_field(
                    ui,
                    &format!("Dias da semana: {}", task.name),
                    &mut task.days_text,
                    false,
                );
                ui.label("Use Sunday, Monday, Tuesday, Wednesday, Thursday, Friday ou Saturday.");
            }
        });
        ui.add_space(8.0);
    }
    if draft.more_tasks > 0 {
        ui.label(format!(
            "Mais {} tarefa(s) são preservadas e não são alteradas nesta tela.",
            draft.more_tasks
        ));
    }
}

fn oauth_form(ui: &mut egui::Ui, draft: &mut OAuthDraft) {
    ui.add_space(16.0);
    heading(ui, "OAuth do Gmail");
    text_field(ui, "Client ID do Gmail", &mut draft.client_id, false);
    text_field(ui, "Client Secret do Gmail", &mut draft.client_secret, true);
    text_field(
        ui,
        "Projeto do Gmail (opcional)",
        &mut draft.project_id,
        false,
    );
}

fn password_form(ui: &mut egui::Ui, password: &mut String, confirmation: &mut String) {
    ui.add_space(16.0);
    heading(ui, "Alterar senha do painel web");
    ui.label("A senha atual nunca é exibida. As sessões existentes serão invalidadas.");
    text_field(ui, "Nova senha", password, true);
    text_field(ui, "Confirmar senha", confirmation, true);
}

fn text_field(ui: &mut egui::Ui, label: &str, value: &mut String, password: bool) -> bool {
    let label = ui.label(label);
    let width = ui.available_width();
    let response = ui
        .add_sized(
            [width, ui.spacing().interact_size.y],
            egui::TextEdit::singleline(value).password(password),
        )
        .labelled_by(label.id);
    response.changed()
}

fn file_path_field(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut String,
    root: &Path,
    filters: &[&str],
) {
    ui.horizontal(|ui| {
        let label = ui.label(label);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Selecionar arquivo").clicked() {
                let dialog = filters.iter().fold(
                    rfd::FileDialog::new().set_directory(root),
                    |dialog, filter| dialog.add_filter(*filter, &[*filter]),
                );
                if let Some(path) = dialog.pick_file() {
                    *value = path.display().to_string();
                }
            }
            ui.add_sized(
                [ui.available_width(), ui.spacing().interact_size.y],
                egui::TextEdit::singleline(value),
            )
            .labelled_by(label.id);
        });
    });
}
