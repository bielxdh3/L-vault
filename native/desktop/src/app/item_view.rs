//! Actions on one thing chosen on another screen: saving or opening a temporary copy, deleting a
//! stored file, and checking what one backup sealed.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui::{self, WidgetInfo, accesskit::Role};

use super::maintenance_view::Upkeep;
use super::{DesktopApp, announced, field};
use crate::dashboard::{ManagedRoots, lexical_path};
use crate::maintenance::{DELETE, DELETE_EMAIL, VERIFY, delete_arguments, verify_arguments};

#[derive(Default)]
pub(super) struct ItemActions {
    pub(super) removal: Upkeep,
    pub(super) verify: Upkeep,
    save: SaveCopy,
    open: OpenCopy,
    // The manifest check's form, and why it cannot be asked for yet.
    run: String,
    sha256: String,
    problem: Option<&'static str>,
}

pub(super) struct SaveRequest {
    pub(super) root: PathBuf,
    pub(super) source: PathBuf,
    pub(super) file_name: String,
}

pub(super) struct OpenRequest {
    pub(super) root: PathBuf,
    pub(super) source: PathBuf,
    file_name: String,
}

#[derive(Default)]
struct SaveCopy {
    request: Option<SaveRequest>,
    receiver: Option<Receiver<Result<PathBuf, String>>>,
    result: Option<String>,
}

#[derive(Default)]
struct OpenCopy {
    confirmation: Option<OpenRequest>,
    confirmation_focus: bool,
    receiver: Option<Receiver<Result<PathBuf, String>>>,
    ready: Option<Result<PathBuf, String>>,
    notice: Option<String>,
}

#[derive(Default)]
pub(super) struct TemporaryCopies {
    root: Option<PathBuf>,
    session: Option<PathBuf>,
    _lock: Option<fs::File>,
    next_session: u64,
    next_copy: u64,
    failure: Option<String>,
}

impl ItemActions {
    pub(super) fn forget_questions(&mut self) {
        self.removal.forget_question();
        self.verify.forget_question();
        self.open.cancel();
        self.run.clear();
        self.sha256.clear();
        self.problem = None;
    }

    // Returns the file and vault whose successful deletion needs a refresh.
    pub(super) fn poll(&mut self, context: &egui::Context) -> Option<(PathBuf, String)> {
        self.verify.poll(context);
        self.save.poll(context);
        self.open.poll(context);
        if self.removal.poll(context) {
            self.removal.completed_target()
        } else {
            None
        }
    }

    pub(super) fn save_copy_enabled(&self) -> bool {
        self.save.idle() && self.open.idle() && self.removal.idle()
    }

    pub(super) fn request_save_copy(&mut self, root: PathBuf, source: PathBuf) {
        self.dismiss_notices();
        self.save.request(root, source);
    }

    pub(super) fn take_save_request(&mut self) -> Option<SaveRequest> {
        self.save.request.take()
    }

    pub(super) fn start_save_copy(&mut self, request: SaveRequest, destination: PathBuf) {
        self.dismiss_notices();
        self.save.start(request, destination);
    }

    pub(super) fn request_open_copy(&mut self, root: PathBuf, source: PathBuf) {
        self.dismiss_notices();
        if self.save.idle() {
            self.open.request(root, source);
        }
    }

    pub(super) fn show_open_copy_warning(&mut self, ui: &mut egui::Ui) -> Option<OpenRequest> {
        self.open.show(ui)
    }

    pub(super) fn start_open_copy(&mut self, request: OpenRequest, copies: &mut TemporaryCopies) {
        self.dismiss_notices();
        self.open.start(request, copies);
    }

    pub(super) fn take_open_copy_result(&mut self) -> Option<Result<PathBuf, String>> {
        self.open.ready.take()
    }

    pub(super) fn cancel_open_copy(&mut self) {
        self.open.cancel();
    }

    pub(super) fn dismiss_open_copy_confirmation(&mut self) {
        self.open.dismiss_confirmation();
    }

    pub(super) fn show_save_status(&mut self, ui: &mut egui::Ui) {
        self.save.show(ui);
    }

    pub(super) fn action_notice(&mut self, message: String) {
        self.dismiss_notices();
        self.save.result = Some(message);
    }

    pub(super) fn dismiss_notices(&mut self) {
        self.save.result = None;
        self.open.notice = None;
    }
}

impl OpenCopy {
    fn idle(&self) -> bool {
        self.confirmation.is_none() && self.receiver.is_none() && self.ready.is_none()
    }

    fn request(&mut self, root: PathBuf, source: PathBuf) {
        if !self.idle() || !can_open_generic_file(&source) {
            return;
        }
        let file_name = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "arquivo".to_owned());
        self.confirmation = Some(OpenRequest {
            root,
            source,
            file_name,
        });
        self.confirmation_focus = true;
    }

    fn show(&mut self, ui: &mut egui::Ui) -> Option<OpenRequest> {
        let mut confirm = false;
        let mut cancel = false;
        if let Some(request) = &self.confirmation {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let title = "Abrir uma cópia sem criptografia?";
                let heading = ui.heading(title);
                heading.widget_info(|| WidgetInfo::labeled(Role::Heading, true, title));
                ui.label(format!(
                    "Para abrir {}, o L-Vault vai criar uma cópia sem criptografia em uma pasta privada do app. A cópia será removida ao trocar de cofre ou fechar o app; se o app encerrar inesperadamente, será removida na próxima abertura.",
                    request.file_name
                ));
                ui.horizontal(|ui| {
                    let cancel_button = ui.button("Cancelar abertura");
                    if self.confirmation_focus {
                        cancel_button.request_focus();
                        cancel_button.scroll_to_me(None);
                    }
                    cancel = cancel_button.clicked()
                        || ui.input(|input| input.key_pressed(egui::Key::Escape));
                    let button = ui.button("Continuar e abrir");
                    confirm = button.clicked();
                });
            });
            self.confirmation_focus = false;
        } else if self.receiver.is_some() {
            announced(ui, "Preparando cópia temporária sem criptografia…");
        } else if let Some(notice) = self.notice.as_deref() {
            announced(ui, notice);
        }

        if cancel {
            self.dismiss_confirmation();
            self.notice = None;
        } else if confirm {
            return self.confirmation.take();
        }
        None
    }

    fn start(&mut self, request: OpenRequest, copies: &mut TemporaryCopies) {
        if !self.idle() {
            return;
        }
        self.notice = None;
        if !can_open_generic_file(&request.source) {
            self.notice = Some("Esse tipo de arquivo só pode ser salvo como cópia.".to_owned());
            return;
        }
        let destination = match copies.next_destination(&request.file_name) {
            Ok(path) => path,
            Err(error) => {
                self.notice = Some(format!(
                    "Não foi possível preparar a pasta privada temporária: {error}. Use Salvar cópia."
                ));
                return;
            }
        };
        let (sender, receiver) = mpsc::channel();
        match std::thread::Builder::new()
            .name("lvault-open-copy".to_owned())
            .spawn(move || {
                let result = copy_open_vault_file(&request.root, &request.source, &destination)
                    .map(|()| destination.clone())
                    .map_err(copy_error_message);
                let _ = sender.send(result);
            }) {
            Ok(_) => self.receiver = Some(receiver),
            Err(error) => {
                self.notice = Some(format!(
                    "Não foi possível iniciar a cópia temporária: {error}."
                ));
            }
        }
    }

    fn poll(&mut self, context: &egui::Context) {
        let Some(receiver) = &self.receiver else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => {
                Some(Err("A cópia temporária terminou sem resposta.".to_owned()))
            }
            Err(TryRecvError::Empty) => None,
        };
        if let Some(result) = result {
            self.receiver = None;
            self.ready = Some(result);
            context.request_repaint();
        } else {
            context.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn cancel(&mut self) {
        self.dismiss_confirmation();
        self.receiver = None;
        self.ready = None;
        self.notice = None;
    }

    fn dismiss_confirmation(&mut self) {
        self.confirmation = None;
        self.confirmation_focus = false;
    }
}

impl TemporaryCopies {
    pub(super) fn initialize_default(&mut self) {
        let Some(app_data) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else {
            self.failure = Some("LOCALAPPDATA não está definido".to_owned());
            return;
        };
        match Self::initialize_at(&app_data) {
            Ok(copies) => *self = copies,
            Err(error) => self.failure = Some(error.to_string()),
        }
    }

    fn initialize_at(app_data: &Path) -> io::Result<Self> {
        if !app_data.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a pasta de dados do usuário não é absoluta",
            ));
        }
        let app_data = fs::canonicalize(app_data)?;
        if !app_data.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "a pasta de dados do usuário não é uma pasta",
            ));
        }
        let app_folder = app_data.join("L-Vault");
        ensure_real_directory(&app_folder)?;
        let root = app_folder.join("open-copies");
        ensure_real_directory(&root)?;
        let root = fs::canonicalize(root)?;
        if !root.starts_with(&app_data) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "a pasta temporária escapou da pasta privada do aplicativo",
            ));
        }
        let lock = acquire_app_lock(&root)?;
        remove_stale_sessions(&root)?;
        let mut copies = Self {
            root: Some(root),
            session: None,
            _lock: Some(lock),
            next_session: 0,
            next_copy: 0,
            failure: None,
        };
        copies.create_session()?;
        Ok(copies)
    }

    fn next_destination(&mut self, file_name: &str) -> io::Result<PathBuf> {
        if self.root.is_none() {
            let app_data = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA não está definido")
                })?;
            *self = Self::initialize_at(&app_data)?;
        }
        if let Some(failure) = self.failure.clone() {
            let Some(root) = &self.root else {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, failure));
            };
            remove_stale_sessions(root)?;
            self.session = None;
            self.failure = None;
        }
        if self.session.is_none() {
            self.create_session()?;
        }
        let session = self.session.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "a sessão temporária privada não está disponível",
            )
        })?;
        let index = self.next_copy;
        self.next_copy = self.next_copy.saturating_add(1);
        lexical_path(&session.join(format!("open-{index}-{}", safe_copy_name(file_name))))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "temporary copy path cannot be represented for the file manager",
                )
            })
    }

    fn create_session(&mut self) -> io::Result<()> {
        let root = self.root.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "a pasta privada temporária do app não foi inicializada",
            )
        })?;
        for _ in 0..100 {
            let index = self.next_session;
            self.next_session = self.next_session.saturating_add(1);
            let session = root.join(format!("open-session-{}-{index}", std::process::id()));
            match fs::create_dir(&session) {
                Ok(()) => {
                    self.session = Some(session);
                    return Ok(());
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "não foi possível criar uma sessão temporária privada exclusiva",
        ))
    }

    pub(super) fn clear_session(&mut self) -> io::Result<()> {
        let Some(session) = self.session.take() else {
            return Ok(());
        };
        match remove_owned_entry(&session) {
            Ok(()) => {
                self.failure = None;
                Ok(())
            }
            Err(error) => {
                self.failure = Some(error.to_string());
                self.session = Some(session);
                Err(error)
            }
        }
    }
}

impl Drop for TemporaryCopies {
    fn drop(&mut self) {
        let _ = self.clear_session();
    }
}

fn ensure_real_directory(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() => {
            Ok(())
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "a pasta privada já existe, mas não é uma pasta real",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(path),
        Err(error) => Err(error),
    }
}

fn remove_stale_sessions(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("open-session-")
        {
            // A default app may still hold a copy open; retry it on the next start.
            let _ = remove_owned_entry(&entry.path());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn acquire_app_lock(root: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt as _;

    let path = root.join("open-copies.lock");
    for _ in 0..2 {
        match fs::symlink_metadata(&path) {
            Ok(metadata)
                if metadata.file_type().is_file() && !metadata.file_type().is_symlink() =>
            {
                return OpenOptions::new()
                    .read(true)
                    .write(true)
                    .share_mode(0)
                    .open(path);
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "o arquivo de exclusão da pasta temporária não é um arquivo real",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .share_mode(0)
                    .open(&path)
                {
                    Ok(file) => return Ok(file),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "outra instância do L-Vault está usando as cópias temporárias",
    ))
}

#[cfg(not(windows))]
fn acquire_app_lock(_: &Path) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "cópias temporárias do aplicativo estão disponíveis apenas no Windows",
    ))
}

fn remove_owned_entry(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn safe_copy_name(name: &str) -> String {
    let mut safe: String = name
        .chars()
        .map(|character| {
            if character.is_control() || "<>:\"/\\|?*".contains(character) {
                '_'
            } else {
                character
            }
        })
        .collect();
    safe = safe.trim_end_matches([' ', '.']).to_owned();
    if safe.is_empty() {
        safe.push_str("arquivo");
    }
    let stem = safe
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
    {
        safe.insert(0, '_');
    }
    safe
}

impl SaveCopy {
    fn idle(&self) -> bool {
        self.request.is_none() && self.receiver.is_none()
    }

    fn request(&mut self, root: PathBuf, source: PathBuf) {
        if !self.idle() {
            return;
        }
        self.result = None;
        let file_name = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "arquivo".to_owned());
        self.request = Some(SaveRequest {
            root,
            source,
            file_name,
        });
    }

    fn start(&mut self, request: SaveRequest, destination: PathBuf) {
        if !self.idle() {
            return;
        }
        self.result = None;
        let (sender, receiver) = mpsc::channel();
        match std::thread::Builder::new()
            .name("lvault-save-copy".to_owned())
            .spawn(move || {
                let result = copy_vault_file(&request.root, &request.source, &destination)
                    .map(|()| destination.clone())
                    .map_err(copy_error_message);
                let _ = sender.send(result);
            }) {
            Ok(_) => self.receiver = Some(receiver),
            Err(error) => {
                self.result = Some(format!("Não foi possível iniciar a cópia: {error}."));
            }
        }
    }

    fn poll(&mut self, context: &egui::Context) {
        let Some(receiver) = &self.receiver else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err("A cópia terminou sem resposta.".to_owned()),
            Err(TryRecvError::Empty) => {
                context.request_repaint_after(Duration::from_millis(100));
                return;
            }
        };
        self.receiver = None;
        self.result = result.err();
        context.request_repaint();
    }

    fn show(&mut self, ui: &mut egui::Ui) {
        if self.receiver.is_some() {
            announced(ui, "Salvando cópia…");
        } else if let Some(result) = self.result.as_deref() {
            announced(ui, result);
        }
    }
}

fn copy_error_message(error: io::Error) -> String {
    match error.kind() {
        io::ErrorKind::AlreadyExists => {
            "Esse destino já existe. Escolha outro nome ou local.".to_owned()
        }
        io::ErrorKind::PermissionDenied => {
            "Não foi possível acessar o arquivo ou destino. Verifique as permissões e tente outro local."
                .to_owned()
        }
        io::ErrorKind::NotFound => {
            "O arquivo não está mais disponível no cofre. Atualize a tela e tente novamente."
                .to_owned()
        }
        _ => format!(
            "Não foi possível salvar a cópia: {error}. Verifique o destino e tente novamente."
        ),
    }
}

fn copy_vault_file(root: &Path, source: &Path, destination: &Path) -> io::Result<()> {
    let source = file_in_vault(root, source)?;
    let mut input = fs::File::open(source)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    if let Err(error) = io::copy(&mut input, &mut output) {
        drop(output);
        return Err(remove_partial(destination, error));
    }
    if let Err(error) = output.sync_all() {
        drop(output);
        return Err(remove_partial(destination, error));
    }
    Ok(())
}

fn copy_open_vault_file(root: &Path, source: &Path, destination: &Path) -> io::Result<()> {
    copy_vault_file(root, source, destination)?;
    if let Err(error) = mark_as_internet_download(destination) {
        return Err(remove_partial(destination, error));
    }
    Ok(())
}

pub(super) fn file_in_vault(root: &Path, source: &Path) -> io::Result<PathBuf> {
    let root = fs::canonicalize(root)?;
    let source = source.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "source path cannot be represented as text",
        )
    })?;
    let managed = ManagedRoots::new(&root, &root, &["vault"]);
    let Some(source) = managed.allowed_path(Some(source)) else {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "source is not a regular file inside the vault",
        ));
    };
    if !source.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "source is not a regular file inside the vault",
        ));
    }
    lexical_path(&source).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "source path cannot be represented for the file manager",
        )
    })
}

#[cfg(windows)]
fn zone_identifier_path(path: &Path) -> PathBuf {
    let mut stream = path.as_os_str().to_os_string();
    stream.push(":Zone.Identifier");
    PathBuf::from(stream)
}

#[cfg(windows)]
fn mark_as_internet_download(path: &Path) -> io::Result<()> {
    fs::write(
        zone_identifier_path(path),
        b"[ZoneTransfer]\r\nZoneId=3\r\n",
    )
}

#[cfg(not(windows))]
fn mark_as_internet_download(_: &Path) -> io::Result<()> {
    Ok(())
}

fn remove_partial(destination: &Path, error: io::Error) -> io::Error {
    match fs::remove_file(destination) {
        Ok(()) => error,
        Err(cleanup) => io::Error::other(format!(
            "{error}; incomplete destination could not be removed: {cleanup}"
        )),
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

pub(super) fn save_button(ui: &mut egui::Ui, name: &str, enabled: bool) -> bool {
    let button = ui.add_enabled(enabled, egui::Button::new("Salvar cópia…"));
    let spoken = format!("Salvar cópia: {name}");
    button.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, &spoken));
    if button.gained_focus() {
        button.scroll_to_me(None);
    }
    button.clicked()
}

pub(super) fn open_default_button(ui: &mut egui::Ui, name: &str, enabled: bool) -> bool {
    let button = ui.add_enabled(enabled, egui::Button::new("Abrir no aplicativo padrão"));
    let spoken = format!("Abrir no aplicativo padrão: {name}");
    button.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, &spoken));
    if button.gained_focus() {
        button.scroll_to_me(None);
    }
    button.clicked()
}

// Only passive formats with a known default-open behavior are offered to external apps.
const OPENABLE_EXTENSIONS: &[&str] = &[
    "pdf", "txt", "eml", "docx", "xlsx", "pptx", "jpg", "jpeg", "png", "gif", "webp", "heic",
    "tif", "tiff", "bmp", "avif", "ico", "mp3", "m4a", "wav", "flac", "aac", "ogg", "opus", "wma",
    "mp4", "mov", "avi", "mkv", "webm", "3gp", "m4v",
];

pub(super) fn can_open_generic_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if name.contains(':') {
        return false;
    }
    let name = name.trim_end_matches([' ', '.']);
    let Some((_, extension)) = name.rsplit_once('.') else {
        return false;
    };
    let extension = extension.trim_end_matches([' ', '.']).to_ascii_lowercase();
    OPENABLE_EXTENSIONS.contains(&extension.as_str())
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

    pub(super) fn dashboard_removal_card(&mut self, ui: &mut egui::Ui) {
        if let Some(root) = self.dashboard_root.clone() {
            self.actions.removal.show(ui, &root, self.busy);
        }
    }

    pub(super) fn ask_removal(&mut self, context: &egui::Context, stored: String) {
        if let Some(root) = self.dashboard_root.clone() {
            let arguments = delete_arguments(&stored);
            let subject = Some(subject(&stored));
            self.actions
                .removal
                .ask(&DELETE, root, arguments, subject, None, self.program);
            context.request_repaint();
        }
    }

    pub(super) fn ask_email_removal(
        &mut self,
        context: &egui::Context,
        stored: String,
        target: String,
    ) {
        if let Some(root) = self.dashboard_root.clone() {
            let arguments = delete_arguments(&stored);
            let subject = Some(subject(&stored));
            self.actions.removal.ask(
                &DELETE_EMAIL,
                root,
                arguments,
                subject,
                Some(target),
                self.program,
            );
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
                    actions.verify.ask(
                        &VERIFY,
                        root.clone(),
                        arguments,
                        subject,
                        None,
                        self.program,
                    );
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
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use egui_kittest::{Harness, kittest::Queryable as _};

    use super::super::tests::evidence_path;
    use super::super::{DashboardState, Screen};
    use super::*;
    use crate::dashboard::DashboardData;
    use crate::gmail::GmailMessage;
    use crate::maintenance::Outcome;

    type Calls = Arc<Mutex<Vec<(&'static str, Vec<String>)>>>;

    static NEXT_COPY_ROOT: AtomicU64 = AtomicU64::new(0);
    thread_local! {
        static OPENED_MEDIA: std::cell::RefCell<Vec<PathBuf>> = const {
            std::cell::RefCell::new(Vec::new())
        };
    }

    struct CopyRoot(PathBuf);

    impl CopyRoot {
        fn new() -> Self {
            let id = NEXT_COPY_ROOT.fetch_add(1, Ordering::Relaxed);
            let root =
                std::env::temp_dir().join(format!("lvault-save-copy-{}-{id}", std::process::id()));
            std::fs::create_dir_all(&root).expect("create disposable copy root");
            Self(root)
        }
    }

    impl Drop for CopyRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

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
    fn dashboard_recent_files_offer_default_open_and_save_for_generic_files() {
        let (mut app, _) = app(Screen::Dashboard);
        app.dashboard = DashboardState::Loaded(DashboardData {
            recent_files: vec![
                crate::dashboard::DashboardFile {
                    name: "praia.jpg".to_owned(),
                    stored_path: "C:/synthetic-vault/vault/fotos/praia.jpg".to_owned(),
                    file: PathBuf::from("C:/synthetic-vault/vault/fotos/praia.jpg"),
                    source: "Fotos".to_owned(),
                    media_type: "photo".to_owned(),
                    size_bytes: 10,
                    exists: true,
                },
                crate::dashboard::DashboardFile {
                    name: "notas.txt".to_owned(),
                    stored_path: "C:/synthetic-vault/vault/manual/notas.txt".to_owned(),
                    file: PathBuf::from("C:/synthetic-vault/vault/manual/notas.txt"),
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
        harness.get_by_role_and_label(Role::Button, "Abrir no aplicativo padrão: notas.txt");
        harness.get_by_role_and_label(Role::Button, "Salvar cópia: notas.txt");
        harness
            .get_by_role_and_label(Role::Button, "Salvar cópia: notas.txt")
            .click();
        harness.step();
        let request = harness.state_mut().actions.take_save_request();
        assert_eq!(
            request.map(|request| request.source),
            Some(PathBuf::from("C:/synthetic-vault/vault/manual/notas.txt"))
        );
    }

    #[test]
    fn dashboard_recent_file_delete_requires_confirmation_and_uses_index_path() {
        let (mut app, calls) = app(Screen::Dashboard);
        app.message = None;
        app.opened = None;
        app.dashboard = DashboardState::Loaded(DashboardData {
            recent_files: vec![crate::dashboard::DashboardFile {
                name: "notas.txt".to_owned(),
                stored_path: "C:/synthetic-vault/vault/manual/./notas.txt".to_owned(),
                file: PathBuf::from("C:/synthetic-vault/vault/manual/notas.txt"),
                source: "Arquivo".to_owned(),
                media_type: "file".to_owned(),
                size_bytes: 12,
                exists: true,
            }],
            ..DashboardData::default()
        });
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();

        press(&mut harness, "Excluir do cofre: notas.txt");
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

        press(&mut harness, "Excluir do cofre: notas.txt");
        press(&mut harness, "Excluir definitivamente");

        assert_eq!(
            *calls.lock().expect("calls"),
            [(
                "delete-file",
                vec![
                    "--".to_owned(),
                    "C:/synthetic-vault/vault/manual/./notas.txt".to_owned(),
                ]
            )]
        );
        harness.get_by_role_and_label(
            Role::Status,
            "Arquivo: C:/synthetic-vault/vault/manual/./notas.txt — Resultado: terminou com erro (código 1).",
        );
    }

    #[test]
    fn executables_scripts_shortcuts_and_active_documents_are_save_only() {
        let (mut app, _) = app(Screen::Dashboard);
        let names = [
            "report.pdf",
            "program.exe",
            "batch.cmd",
            "script.ps1",
            "shortcut.lnk",
            "internet.url",
            "macro.docm",
            "macro.xls",
            "addin.xll",
            "page.html",
            "console.msc",
            "help.chm",
            "installer.appinstaller",
            "settings.settingcontent-ms",
            "support.diagcab",
            "remote.jnlp",
            "policy.wsc",
            "script.sct",
            "script.pyz",
            "bytecode.pyc",
            "disk.iso",
            "disk.img",
            "addin.ppam",
            "addin.ppa",
            "macro.xlm",
            "macro.xlw",
        ];
        app.dashboard = DashboardState::Loaded(DashboardData {
            recent_files: names
                .iter()
                .map(|name| crate::dashboard::DashboardFile {
                    name: (*name).to_owned(),
                    stored_path: format!("C:/synthetic-vault/vault/manual/{name}"),
                    file: PathBuf::from(format!("C:/synthetic-vault/vault/manual/{name}")),
                    source: "Arquivo".to_owned(),
                    media_type: "file".to_owned(),
                    size_bytes: 12,
                    exists: true,
                })
                .collect(),
            ..DashboardData::default()
        });
        let mut harness = harness(app, 1260.0, 1000.0);
        harness.step();

        harness.get_by_role_and_label(Role::Button, "Abrir no aplicativo padrão: report.pdf");
        for name in &names[1..] {
            assert!(
                harness
                    .query_by_label(&format!("Abrir no aplicativo padrão: {name}"))
                    .is_none(),
                "{name} must not be offered to an external program"
            );
        }
        for name in names {
            harness.get_by_role_and_label(Role::Button, &format!("Salvar cópia: {name}"));
        }
    }

    #[test]
    fn only_known_passive_file_types_can_open() {
        for name in [
            "program.EXE",
            "program.com",
            "program.scr",
            "program.exe.",
            "program.exe ",
            "script.Ps1",
            "script.vbs",
            "shortcut.LNK",
            "shortcut.URL",
            "active.html",
            "macro.doc",
            "macro.XLSM",
            "console.msc",
            "help.chm",
            "installer.appinstaller",
            "settings.settingcontent-ms",
            "support.diagcab",
            "remote.jnlp",
            "policy.wsc",
            "script.sct",
            "script.pyz",
            "bytecode.pyc",
            "disk.iso",
            "disk.img",
            "addin.ppam",
            "addin.ppa",
            "macro.xlm",
            "macro.xlw",
            "unknown.bin",
            "sem-extensao",
        ] {
            assert!(
                !can_open_generic_file(PathBuf::from(format!("C:/vault/{name}")).as_path()),
                "{name} must not open externally"
            );
        }
        for name in [
            "notes.txt",
            "report.pdf",
            "message.eml",
            "scan.jpg",
            "clip.mp4",
            "audio.mp3",
            "plan.docx",
            "sheet.xlsx",
            "slides.pptx",
        ] {
            assert!(
                can_open_generic_file(PathBuf::from(format!("C:/vault/{name}")).as_path()),
                "{name} is on the passive-file allowlist"
            );
        }
    }

    fn capture_media_open(path: &std::path::Path) -> std::io::Result<()> {
        assert!(
            !path.to_string_lossy().starts_with(r"\\?\"),
            "the default app must receive a path without the Windows verbatim prefix"
        );
        OPENED_MEDIA.with(|opened| opened.borrow_mut().push(path.to_owned()));
        Ok(())
    }

    #[cfg(windows)]
    fn capture_marked_media_open(path: &std::path::Path) -> std::io::Result<()> {
        let marker = std::fs::read(zone_identifier_path(path))?;
        assert_eq!(marker.as_slice(), b"[ZoneTransfer]\r\nZoneId=3\r\n");
        capture_media_open(path)
    }

    #[test]
    fn dashboard_opens_a_contained_photo_through_the_existing_media_handler() {
        let root = CopyRoot::new();
        let source = root.0.join("vault/photos/praia.jpg");
        std::fs::create_dir_all(source.parent().expect("photo parent"))
            .expect("create synthetic photo folder");
        std::fs::write(&source, b"foto sintetica").expect("write synthetic photo");
        let source = std::fs::canonicalize(source).expect("resolve synthetic photo");
        let expected = crate::dashboard::lexical_path(&source).expect("Explorer-compatible path");
        OPENED_MEDIA.with(|opened| opened.borrow_mut().clear());

        let (mut app, _) = app(Screen::Dashboard);
        app.dashboard_root = Some(root.0.clone());
        app.photos.open = capture_media_open;
        app.dashboard = DashboardState::Loaded(DashboardData {
            recent_files: vec![crate::dashboard::DashboardFile {
                name: "praia.jpg".to_owned(),
                stored_path: source.to_string_lossy().into_owned(),
                file: source,
                source: "Fotos".to_owned(),
                media_type: "photo".to_owned(),
                size_bytes: 14,
                exists: true,
            }],
            ..DashboardData::default()
        });
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();

        harness
            .get_by_role_and_label(Role::Button, "Abrir no aplicativo padrão: praia.jpg")
            .click();
        harness.step();

        OPENED_MEDIA.with(|opened| assert_eq!(*opened.borrow(), [expected]));
    }

    #[test]
    fn gmail_attachments_offer_default_open_and_save_without_revealing_the_source() {
        let (mut app, _) = app(Screen::Gmail);
        let source = PathBuf::from("C:/synthetic-vault/vault/gmail/attachments/relatorio.txt");
        app.message = Some(GmailMessage {
            attachments: vec![
                crate::gmail::GmailAttachment {
                    name: "relatorio.txt".to_owned(),
                    mime_type: "text/plain".to_owned(),
                    size_bytes: 12,
                    file: Some(source.clone()),
                },
                crate::gmail::GmailAttachment {
                    name: "programa.exe".to_owned(),
                    mime_type: "application/octet-stream".to_owned(),
                    size_bytes: 12,
                    file: Some(PathBuf::from(
                        "C:/synthetic-vault/vault/gmail/attachments/programa.exe",
                    )),
                },
            ],
            ..GmailMessage::default()
        });
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();

        harness.get_by_role_and_label(Role::Button, "Abrir no aplicativo padrão: relatorio.txt");
        harness.get_by_role_and_label(Role::Button, "Salvar cópia: programa.exe");
        assert!(
            harness
                .query_by_label("Abrir no aplicativo padrão: programa.exe")
                .is_none()
        );
        harness
            .get_by_role_and_label(Role::Button, "Salvar cópia: relatorio.txt")
            .click();
        harness.step();
        assert!(
            harness
                .query_by_label("Mostrar na pasta: relatorio.txt")
                .is_none()
        );
        let request = harness.state_mut().actions.take_save_request();
        assert_eq!(request.map(|request| request.source), Some(source));
    }

    #[test]
    fn gmail_attachment_open_warns_before_opening_a_private_plaintext_copy() {
        let root = CopyRoot::new();
        let source = root.0.join("vault/gmail/attachments/relatorio.txt");
        std::fs::create_dir_all(source.parent().expect("source parent"))
            .expect("create synthetic attachment folder");
        std::fs::write(&source, b"conteudo de anexo").expect("write synthetic attachment");
        let source = std::fs::canonicalize(source).expect("resolve synthetic attachment");
        let copies = TemporaryCopies::initialize_at(&root.0)
            .expect("initialize the private app-data folder");
        let session = copies.session.clone().expect("temporary session");
        let expected_session =
            crate::dashboard::lexical_path(&session).expect("Explorer-compatible session path");
        let (mut app, _) = app(Screen::Gmail);
        app.dashboard_root = Some(root.0.clone());
        app.temporary_copies = copies;
        #[cfg(windows)]
        {
            app.photos.open = capture_marked_media_open;
        }
        #[cfg(not(windows))]
        {
            app.photos.open = capture_media_open;
        }
        app.message = Some(GmailMessage {
            attachments: vec![crate::gmail::GmailAttachment {
                name: "relatorio.txt".to_owned(),
                mime_type: "text/plain".to_owned(),
                size_bytes: 16,
                file: Some(source.clone()),
            }],
            ..GmailMessage::default()
        });
        OPENED_MEDIA.with(|opened| opened.borrow_mut().clear());
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();

        harness
            .get_by_role_and_label(Role::Button, "Abrir no aplicativo padrão: relatorio.txt")
            .click();
        harness.step();
        harness.step();
        harness.get_by_role_and_label(Role::Heading, "Abrir uma cópia sem criptografia?");
        harness.get_by_role_and_label(Role::Button, "Continuar e abrir");
        assert!(OPENED_MEDIA.with(|opened| opened.borrow().is_empty()));
        assert!(
            std::fs::read_dir(&session)
                .expect("read empty temporary session")
                .next()
                .is_none()
        );

        harness
            .get_by_role_and_label(Role::Button, "Continuar e abrir")
            .click();
        for _ in 0..200 {
            harness.step();
            if !OPENED_MEDIA.with(|opened| opened.borrow().is_empty()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let opened = OPENED_MEDIA.with(|opened| opened.borrow().clone());
        assert_eq!(opened.len(), 1);
        assert_ne!(opened[0], source);
        assert!(opened[0].starts_with(&expected_session));
        assert_eq!(
            std::fs::read(&opened[0]).expect("read temporary open copy"),
            b"conteudo de anexo"
        );
        assert_eq!(
            std::fs::read(&source).expect("read unchanged source attachment"),
            b"conteudo de anexo"
        );
    }

    #[cfg(windows)]
    #[test]
    fn enter_on_open_copy_confirmation_cancels_before_creating_plaintext() {
        let root = CopyRoot::new();
        let source = root.0.join("vault/gmail/mensagem.txt");
        std::fs::create_dir_all(source.parent().expect("source parent"))
            .expect("create synthetic message folder");
        std::fs::write(&source, b"conteudo sintetico").expect("write synthetic message");
        let source = std::fs::canonicalize(source).expect("resolve synthetic message");
        let copies = TemporaryCopies::initialize_at(&root.0)
            .expect("initialize the private app-data folder");
        let session = copies.session.clone().expect("temporary session");
        let (mut app, _) = app(Screen::Gmail);
        app.dashboard_root = Some(root.0.clone());
        app.temporary_copies = copies;
        app.photos.open = capture_media_open;
        app.message = Some(GmailMessage {
            file: Some(source),
            ..GmailMessage::default()
        });
        OPENED_MEDIA.with(|opened| opened.borrow_mut().clear());
        let mut harness = harness(app, 1160.0, 760.0);
        harness.run_steps(3);

        harness
            .get_by_role_and_label(
                Role::Button,
                "Abrir no aplicativo padrão: arquivo do e-mail",
            )
            .focus();
        harness.step();
        harness.key_press(egui::Key::Enter);
        harness.run_steps(3);
        harness.get_by_role_and_label(Role::Heading, "Abrir uma cópia sem criptografia?");
        let cancel_focused = harness
            .get_by_role_and_label(Role::Button, "Cancelar abertura")
            .is_focused();
        harness.key_press(egui::Key::Enter);
        for _ in 0..200 {
            harness.step();
            if harness.state().actions.open.receiver.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        assert!(
            cancel_focused,
            "Enter must focus the safe cancel action first"
        );
        assert_eq!(harness.state().actions.open.notice.as_deref(), None);
        assert!(
            std::fs::read_dir(&session)
                .expect("read temporary session")
                .next()
                .is_none(),
            "Enter must not create a plaintext copy"
        );
        assert!(OPENED_MEDIA.with(|opened| opened.borrow().is_empty()));
    }

    #[test]
    fn escape_cancels_a_pending_open_copy_confirmation() {
        let (app, _) = app(Screen::Gmail);
        let mut harness = harness(app, 1160.0, 760.0);
        harness.run_steps(3);

        harness
            .get_by_role_and_label(
                Role::Button,
                "Abrir no aplicativo padrão: arquivo do e-mail",
            )
            .click();
        harness.run_steps(3);
        harness.get_by_role_and_label(Role::Heading, "Abrir uma cópia sem criptografia?");
        harness.key_press(egui::Key::Escape);
        harness.run_steps(3);

        assert!(
            harness
                .query_by_label("Abrir uma cópia sem criptografia?")
                .is_none()
        );
        assert_eq!(harness.state().actions.open.notice.as_deref(), None);
    }

    #[test]
    fn navigating_away_dismisses_a_pending_open_copy_confirmation() {
        let (app, _) = app(Screen::Gmail);
        let mut harness = harness(app, 1160.0, 760.0);
        harness.run_steps(3);

        harness
            .get_by_role_and_label(
                Role::Button,
                "Abrir no aplicativo padrão: arquivo do e-mail",
            )
            .click();
        harness.run_steps(3);
        assert!(!harness.state().actions.save_copy_enabled());

        harness
            .get_by_role_and_label(Role::Button, "Dashboard")
            .click();
        harness.run_steps(3);

        assert_eq!(harness.state().screen, Screen::Dashboard);
        assert!(
            harness
                .query_by_label("Abrir uma cópia sem criptografia?")
                .is_none()
        );
        assert!(harness.state().actions.save_copy_enabled());
    }

    #[test]
    fn save_copy_stays_inside_the_vault_and_never_overwrites_a_destination() {
        let root = CopyRoot::new();
        let source = root.0.join("vault/gmail/attachments/relatorio.txt");
        std::fs::create_dir_all(source.parent().expect("source parent"))
            .expect("create synthetic source folder");
        std::fs::write(&source, b"conteudo sintetico").expect("write synthetic source");
        let source = std::fs::canonicalize(source).expect("resolve synthetic source");
        let exports = root.0.join("exports");
        std::fs::create_dir_all(&exports).expect("create destination folder");
        let destination = exports.join("relatorio.txt");

        copy_vault_file(&root.0, &source, &destination).expect("save the selected copy");
        assert_eq!(
            std::fs::read(&destination).expect("read saved copy"),
            b"conteudo sintetico"
        );
        assert_eq!(
            std::fs::read(&source).expect("read original file"),
            b"conteudo sintetico"
        );

        let existing = exports.join("existente.txt");
        std::fs::write(&existing, b"preservar").expect("write existing destination");
        assert!(copy_vault_file(&root.0, &source, &existing).is_err());
        assert_eq!(
            std::fs::read(&existing).expect("read unchanged destination"),
            b"preservar"
        );

        let outside = root.0.join("outside/generic.txt");
        std::fs::create_dir_all(outside.parent().expect("outside parent"))
            .expect("create outside source folder");
        std::fs::write(&outside, b"outside").expect("write outside source");
        let rejected = exports.join("outside-copy.txt");
        assert!(copy_vault_file(&root.0, &outside, &rejected).is_err());
        assert!(!rejected.exists());
    }

    #[test]
    fn save_copy_runs_in_the_background_without_a_normal_success_status() {
        let root = CopyRoot::new();
        let source = root.0.join("vault/manual/notas.txt");
        std::fs::create_dir_all(source.parent().expect("source parent"))
            .expect("create synthetic source folder");
        std::fs::write(&source, b"nota sintetica").expect("write synthetic source");
        let source = std::fs::canonicalize(source).expect("resolve synthetic source");
        let exports = root.0.join("exports");
        std::fs::create_dir_all(&exports).expect("create destination folder");
        let destination = exports.join("notas.txt");

        let (mut app, _) = app(Screen::Dashboard);
        app.photos.open = capture_media_open;
        OPENED_MEDIA.with(|opened| opened.borrow_mut().clear());
        app.dashboard_root = Some(root.0.clone());
        app.actions
            .request_save_copy(root.0.clone(), source.clone());
        let request = app.actions.take_save_request().expect("save request");
        app.actions.start_save_copy(request, destination.clone());
        let context = egui::Context::default();
        for _ in 0..200 {
            app.actions.poll(&context);
            if app.actions.save.receiver.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(app.actions.save.receiver.is_none());
        assert!(app.actions.save.result.is_none());
        let status = format!("Cópia salva em {}.", destination.display());
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();
        assert!(harness.query_by_label(&status).is_none());
        assert_eq!(
            std::fs::read(&destination).expect("read saved copy"),
            b"nota sintetica"
        );
        assert_eq!(
            std::fs::read(&source).expect("read original file"),
            b"nota sintetica"
        );
        assert!(OPENED_MEDIA.with(|opened| opened.borrow().is_empty()));
    }

    #[test]
    fn file_action_notice_persists_until_another_file_action() {
        let (mut app, _) = app(Screen::Dashboard);
        let notice = "Não foi possível abrir o arquivo no aplicativo padrão.".to_owned();
        app.actions.action_notice(notice.clone());
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();
        harness.get_by_role_and_label(Role::Status, &notice);
        harness.step();
        harness.get_by_role_and_label(Role::Status, &notice);
        assert!(harness.state().actions.save_copy_enabled());

        harness.state_mut().actions.request_open_copy(
            PathBuf::from("C:/vault"),
            PathBuf::from("C:/vault/notes.txt"),
        );
        harness.step();
        assert!(harness.query_by_label(&notice).is_none());
    }

    #[test]
    fn open_copy_error_notice_persists_without_disabling_actions_and_clears_on_navigation() {
        let (mut app, _) = app(Screen::Dashboard);
        let notice = "Não foi possível preparar a pasta privada temporária: erro sintético. Use Salvar cópia."
            .to_owned();
        app.actions.open.notice = Some(notice.clone());
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();
        harness.get_by_role_and_label(Role::Status, &notice);
        harness.step();
        harness.get_by_role_and_label(Role::Status, &notice);
        assert!(harness.state().actions.save_copy_enabled());

        harness.state_mut().navigate_to(Screen::Gmail);
        harness.step();
        assert!(harness.query_by_label(&notice).is_none());
    }

    #[test]
    fn temporary_open_copies_are_removed_on_clear_close_and_next_start() {
        let root = CopyRoot::new();
        let canonical_root = std::fs::canonicalize(&root.0).expect("resolve test root");
        let mut copies = TemporaryCopies::initialize_at(&root.0)
            .expect("initialize the private app-data folder");
        let private_root = root.0.join("L-Vault/open-copies");
        assert!(
            copies
                .root
                .as_deref()
                .expect("private root")
                .starts_with(&canonical_root)
        );
        let active_session = copies.session.clone().expect("active session");
        assert!(TemporaryCopies::initialize_at(&root.0).is_err());
        assert!(
            active_session.exists(),
            "a second app cannot clear live copies"
        );

        let first_session = copies.session.clone().expect("first session");
        let first_file = first_session.join("open-0-notas.txt");
        std::fs::write(&first_file, b"plaintext copy").expect("create temporary copy");
        copies.clear_session().expect("clear the active session");
        assert!(!first_session.exists());

        let destination = copies
            .next_destination("notas.txt")
            .expect("start a new temporary session");
        std::fs::write(&destination, b"plaintext copy").expect("create another temporary copy");
        let closed_session = copies.session.clone().expect("second session");
        drop(copies);
        assert!(!closed_session.exists(), "close removes this app session");

        std::fs::create_dir_all(&private_root).expect("recreate private root");
        let stale_session = private_root.join("open-session-999-0");
        std::fs::create_dir(&stale_session).expect("simulate a crashed app session");
        let stale_file = stale_session.join("open-0-notas.txt");
        std::fs::write(&stale_file, b"leftover plaintext").expect("write leftover copy");

        let reopened = TemporaryCopies::initialize_at(&root.0)
            .expect("next app opening removes stale sessions");
        assert!(!stale_session.exists());
        assert!(!stale_file.exists());
        drop(reopened);
    }

    #[cfg(windows)]
    #[test]
    fn a_copy_locked_by_an_external_app_does_not_block_a_new_open_session() {
        use std::os::windows::fs::OpenOptionsExt as _;

        let root = CopyRoot::new();
        let mut copies = TemporaryCopies::initialize_at(&root.0)
            .expect("initialize the private app-data folder");
        let active_session = copies.session.take().expect("active session");
        let stale_session = copies.root.as_ref().expect("private root").join(format!(
            "open-session-{}-0",
            std::process::id().wrapping_add(1)
        ));
        std::fs::rename(&active_session, &stale_session)
            .expect("simulate a session from a previous app process");
        copies.session = Some(stale_session.clone());
        let stale_file = stale_session.join("open-0-relatorio.txt");
        std::fs::write(&stale_file, b"plaintext copy").expect("write temporary copy");
        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x0000_0001)
            .open(&stale_file)
            .expect("keep the external app's file open without delete sharing");

        assert!(copies.clear_session().is_err());
        drop(copies);

        let mut reopened = TemporaryCopies::initialize_at(&root.0)
            .expect("a locked stale copy must not block app startup");
        let next = reopened
            .next_destination("next.txt")
            .expect("the app can create a new copy session");
        let next_session = reopened.session.as_ref().expect("new session");
        assert!(next.starts_with(
            &crate::dashboard::lexical_path(next_session).expect("Explorer-compatible path")
        ));
        assert!(
            stale_session.exists(),
            "a locked copy is left for a later cleanup"
        );

        drop(locked);
        drop(reopened);
        let cleaned = TemporaryCopies::initialize_at(&root.0)
            .expect("a later start can remove the now-unlocked session");
        assert!(!stale_session.exists());
        drop(cleaned);
    }

    #[test]
    fn switching_vault_clears_the_active_temporary_open_session() {
        let root = CopyRoot::new();
        let first_vault = root.0.join("first-vault");
        let next_vault = root.0.join("next-vault");
        std::fs::create_dir_all(&first_vault).expect("create first vault folder");
        std::fs::create_dir_all(&next_vault).expect("create next vault folder");

        let mut copies = TemporaryCopies::initialize_at(&root.0)
            .expect("initialize the private app-data folder");
        let destination = copies
            .next_destination("notas.txt")
            .expect("create an active temporary session");
        std::fs::write(&destination, b"plaintext copy").expect("create temporary copy");
        let session = copies.session.clone().expect("active session");

        let (mut app, _) = app(Screen::Dashboard);
        app.dashboard_root = Some(first_vault);
        app.temporary_copies = copies;
        app.load_root_with(
            next_vault,
            |_| Ok(DashboardData::default()),
            |_| Ok(crate::health::HealthData::default()),
        );

        assert!(!session.exists(), "vault switch removes plaintext copies");
    }

    #[test]
    fn a_file_is_deleted_only_after_being_confirmed_and_by_its_stored_path() {
        let (app, calls) = app(Screen::Gmail);
        let mut harness = harness(app, 1160.0, 760.0);
        harness.step();

        press(&mut harness, "Excluir do cofre: arquivo do e-mail");
        harness.get_by_role_and_label(
            Role::Heading,
            "Excluir a cópia local deste e-mail? \
             Orçamento sintético, de (remetente desconhecido), Data não identificada",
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
        press(&mut harness, "Cancelar");
        assert!(calls.lock().expect("calls").is_empty());

        press(&mut harness, "Excluir do cofre: arquivo do e-mail");
        press(&mut harness, "Excluir");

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
            .get_by_role_and_label(Role::Button, "Excluir")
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
            .get_by_role_and_label(Role::Button, "Excluir")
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
            .get_by_role_and_label(Role::Button, "Excluir")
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

    #[test]
    fn dashboard_delete_confirmation_has_a_1280_pixel_render() {
        for (width, height) in [(1280, 800), (900, 620)] {
            let (mut app, calls) = app(Screen::Dashboard);
            let stored = "C:/synthetic-vault/vault/manual/relatorio.txt";
            app.dashboard_root = Some(PathBuf::from("C:/synthetic-vault"));
            app.dashboard = DashboardState::Loaded(DashboardData {
                recent_files: vec![crate::dashboard::DashboardFile {
                    name: "relatorio.txt".to_owned(),
                    stored_path: stored.to_owned(),
                    file: PathBuf::from(stored),
                    source: "Arquivo".to_owned(),
                    media_type: "file".to_owned(),
                    size_bytes: 12,
                    exists: true,
                }],
                ..DashboardData::default()
            });
            let mut harness = harness(app, width as f32, height as f32);
            harness.step();

            press(&mut harness, "Excluir do cofre: relatorio.txt");

            assert!(harness.state().dashboard_root.is_some());
            assert!(
                harness
                    .get_by_role_and_label(Role::Button, "Cancelar")
                    .is_focused()
            );
            harness.get_by_label(
                "Apaga o arquivo selecionado e o retira do índice. Para um e-mail, também apaga o texto, o HTML e os anexos não compartilhados. Arquivos compartilhados permanecem. Não há como desfazer.",
            );
            assert!(calls.lock().expect("calls").is_empty());

            let image = harness
                .render()
                .expect("render Dashboard delete confirmation");
            assert_eq!(image.dimensions(), (width, height));
            if let Some(path) = evidence_path(&format!(
                "dashboard-delete-confirm-dark-{width}x{height}.png"
            )) {
                image.save(path).expect("save desktop screenshot evidence");
            }
        }
    }

    #[test]
    fn dashboard_open_warning_has_a_1280_pixel_render() {
        for (width, height) in [(1280, 800), (900, 620)] {
            let root = CopyRoot::new();
            let source = root.0.join("vault/manual/relatorio.txt");
            std::fs::create_dir_all(source.parent().expect("fixture parent"))
                .expect("create fixture vault folder");
            std::fs::write(&source, b"conteudo sintetico").expect("write fixture vault file");
            let source = std::fs::canonicalize(source).expect("resolve fixture file");
            let copies = TemporaryCopies::initialize_at(&root.0)
                .expect("initialize private fixture app folder");
            let session = copies.session.clone().expect("temporary session");
            OPENED_MEDIA.with(|opened| opened.borrow_mut().clear());

            let (mut app, _) = app(Screen::Dashboard);
            app.dashboard_root = Some(root.0.clone());
            app.temporary_copies = copies;
            app.photos.open = capture_media_open;
            app.dashboard = DashboardState::Loaded(DashboardData {
                recent_files: vec![crate::dashboard::DashboardFile {
                    name: "relatorio.txt".to_owned(),
                    stored_path: source.to_string_lossy().into_owned(),
                    file: source,
                    source: "Arquivo".to_owned(),
                    media_type: "file".to_owned(),
                    size_bytes: 18,
                    exists: true,
                }],
                ..DashboardData::default()
            });
            let mut harness = harness(app, width as f32, height as f32);
            harness.step();

            harness
                .get_by_role_and_label(Role::Button, "Abrir no aplicativo padrão: relatorio.txt")
                .click();
            harness.run_steps(3);

            assert!(harness.state().dashboard_root.is_some());
            harness.get_by_role_and_label(Role::Heading, "Abrir uma cópia sem criptografia?");
            assert!(
                harness
                    .get_by_role_and_label(Role::Button, "Cancelar abertura")
                    .is_focused()
            );
            harness.get_by_role_and_label(Role::Button, "Continuar e abrir");
            assert!(OPENED_MEDIA.with(|opened| opened.borrow().is_empty()));
            assert!(
                std::fs::read_dir(&session)
                    .expect("read empty temporary session")
                    .next()
                    .is_none()
            );

            let image = harness.render().expect("render Dashboard open warning");
            assert_eq!(image.dimensions(), (width, height));
            if let Some(path) =
                evidence_path(&format!("dashboard-open-warning-dark-{width}x{height}.png"))
            {
                image.save(path).expect("save desktop screenshot evidence");
            }
        }
    }
}
