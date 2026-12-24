//! Starts the backup routines behind the web buttons and tells whether one is already running.
//!
//! The routines still live in the `localvault` command line, which keeps its own lock, run records
//! and verification; this module only starts it, the way the web panel does.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use yaml_rust2::YamlLoader;

// Same limit as the lock and the web panel: older than this is a leftover, not a running backup.
const STALE_AFTER: Duration = Duration::from_secs(12 * 60 * 60);
// Web panel runs that exclude each other.
const BACKUP_COMMANDS: [&str; 4] = [
    "daily-backup",
    "photos-ingest-takeout",
    "backup-gmail-api",
    "ingest-all",
];
// The web panel looks at the newest status files only.
const STATUS_FILES_CHECKED: usize = 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackupChoice {
    PhotosTakeout,
    Gmail,
    Everything,
    Verify,
}

impl BackupChoice {
    /// The web dashboard's buttons.
    pub const DASHBOARD: [Self; 3] = [Self::PhotosTakeout, Self::Gmail, Self::Everything];
    /// The web backups page's buttons.
    pub const ALL: [Self; 4] = [
        Self::PhotosTakeout,
        Self::Gmail,
        Self::Everything,
        Self::Verify,
    ];

    pub fn command(self) -> &'static str {
        match self {
            Self::PhotosTakeout => "photos-ingest-takeout",
            Self::Gmail => "backup-gmail-api",
            Self::Everything => "daily-backup",
            Self::Verify => "verify",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PhotosTakeout => "Importar Takeout/Fotos",
            Self::Gmail => "Somente Gmail",
            Self::Everything => "Tudo: Gmail, fotos e Takeout",
            Self::Verify => "Verificar cofre",
        }
    }

    pub fn is_backup(self) -> bool {
        BACKUP_COMMANDS.contains(&self.command())
    }
}

/// The command line to run: the one set in `LOCALVAULT_CLI`, else `localvault` from the system
/// path, else the one installed with the app. The opened vault is never searched: a folder from
/// someone else could bring its own program. Relative entries are ignored for the same reason, as
/// the command runs inside the vault.
pub fn find_program(
    configured: Option<OsString>,
    system_path: Option<OsString>,
    app_exe: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(program) = configured.filter(|program| !program.is_empty()) {
        return Some(PathBuf::from(program)).filter(|program| program.is_absolute());
    }
    let name = if cfg!(windows) {
        "localvault.exe"
    } else {
        "localvault"
    };
    let scripts = if cfg!(windows) {
        ".venv/Scripts"
    } else {
        ".venv/bin"
    };
    system_path
        .iter()
        .flat_map(std::env::split_paths)
        .filter(|folder| folder.is_absolute())
        .chain(
            app_exe
                .filter(|exe| exe.is_absolute())
                .into_iter()
                .flat_map(installed_with)
                .map(|folder| folder.join(scripts)),
        )
        .map(|folder| folder.join(name))
        .find(|program| program.is_file())
}

// The app's own folder and, for a build inside the source tree
// (`native/desktop/target/<profile>/`), the tree that `install.ps1` sets up. No other parents:
// some of them may be writable by other users.
fn installed_with(exe: &Path) -> Vec<&Path> {
    let folders: Vec<&Path> = exe.ancestors().skip(1).take(5).collect();
    let mut found: Vec<&Path> = folders.iter().take(1).copied().collect();
    let named = |index: usize, name: &str| {
        folders
            .get(index)
            .and_then(|folder| folder.file_name())
            .is_some_and(|found| found == name)
    };
    if named(1, "target") && named(2, "desktop") && named(3, "native") {
        found.extend(folders.get(4));
    }
    found
}

/// The arguments go straight to the program, never through a shell.
pub fn command_for(program: &Path, root: &Path, choice: BackupChoice) -> Command {
    let mut command = Command::new(program);
    command
        .arg(choice.command())
        .arg("--root")
        .arg(root)
        .current_dir(root)
        // Redirected output would otherwise use the legacy code page and fail on accents.
        .env("PYTHONIOENCODING", "utf-8")
        // Keeps Windows from taking `powershell` or `git` from the vault, the current folder.
        .env("NoDefaultCurrentDirectoryInExePath", "1")
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Starts the routine and returns where its exit code will arrive. The process is not tied to the
/// window: closing the app leaves it running.
pub fn launch(
    program: &Path,
    root: &Path,
    choice: BackupChoice,
) -> io::Result<Receiver<Option<i32>>> {
    // The command line would create an empty vault in a folder that has none.
    if !root.join("db/localvault.sqlite").is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "o índice do cofre não foi encontrado",
        ));
    }
    let logs = root.join("logs");
    fs::create_dir_all(&logs)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let log = File::create(logs.join(format!("manual_{stamp}_{}.log", choice.command())))?;
    let mut child = command_for(program, root, choice)
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("lvault-backup-wait".to_owned())
        .spawn(move || {
            let _ = sender.send(child.wait().ok().and_then(|status| status.code()));
        })?;
    Ok(receiver)
}

/// Whether the command line holds its backup lock, or the web panel has just started a backup.
pub fn backup_running(root: &Path) -> bool {
    let logs = root.join("logs");
    if is_fresh(&logs.join("localvault_backup.lock")) {
        return true;
    }
    let Ok(entries) = fs::read_dir(&logs) else {
        return false;
    };
    let mut statuses: Vec<PathBuf> = entries
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("manual_") && name.ends_with(".json"))
        })
        .collect();
    statuses.sort();
    statuses
        .iter()
        .rev()
        .take(STATUS_FILES_CHECKED)
        .any(|path| says_backup_running(path) && is_fresh(path))
}

// Both files are written once, when the run starts.
fn is_fresh(path: &Path) -> bool {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|written| written.elapsed().map_or(true, |age| age <= STALE_AFTER))
}

// The status file is JSON, which is also YAML; PowerShell writes it with a byte order mark.
fn says_backup_running(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(documents) = YamlLoader::load_from_str(text.trim_start_matches('\u{feff}')) else {
        return false;
    };
    documents.first().is_some_and(|status| {
        status["status"].as_str() == Some("running")
            && status["command"]
                .as_str()
                .is_some_and(|command| BACKUP_COMMANDS.contains(&command))
    })
}
