//! Starts the backup routines behind the web buttons and tells whether one is already running.
//!
//! The routines still live in the `localvault` command line, which keeps its own lock, run records
//! and verification; this module only starts it, the way the web panel does.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use yaml_rust2::Yaml;

use crate::timeline::parse_instant;
use crate::yaml;

// Same limit as the lock and the web panel: older than this is a leftover, not a running backup.
const STALE_AFTER: Duration = Duration::from_secs(12 * 60 * 60);
// Web panel runs that exclude each other.
const BACKUP_COMMANDS: [&str; 4] = [
    "daily-backup",
    "photos-ingest-takeout",
    "backup-gmail-api",
    "ingest-all",
];
// Lock and status files hold a few fields; anything larger is not one.
const RECORD_SIZE_LIMIT: u64 = 64 * 1024;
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
    // Joined part by part, so the path shown for confirmation has one kind of separator.
    let scripts = if cfg!(windows) { "Scripts" } else { "bin" };
    system_path
        .iter()
        .flat_map(std::env::split_paths)
        .filter(|folder| folder.is_absolute())
        .chain(
            app_exe
                .filter(|exe| exe.is_absolute())
                .into_iter()
                .flat_map(installed_with)
                .map(|folder| folder.join(".venv").join(scripts)),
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
    launch_with(program, root, choice, |wait| {
        std::thread::Builder::new()
            .name("lvault-backup-wait".to_owned())
            .spawn(wait)
            .map(drop)
    })
}

fn launch_with(
    program: &Path,
    root: &Path,
    choice: BackupChoice,
    start_monitor: impl FnOnce(Box<dyn FnOnce() + Send>) -> io::Result<()>,
) -> io::Result<Receiver<Option<i32>>> {
    // The command line would create an empty vault in a folder that has none.
    if !is_inside(root, "db/localvault.sqlite") {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "o índice do cofre não foi encontrado dentro dele",
        ));
    }
    // The monitor comes first: once the routine has started, nothing may fail to follow it.
    let (hand_over, started) = mpsc::channel::<Child>();
    let (sender, receiver) = mpsc::channel();
    start_monitor(Box::new(move || {
        if let Ok(mut child) = started.recv() {
            let _ = sender.send(child.wait().ok().and_then(|status| status.code()));
        }
    }))?;

    let logs = root.join("logs");
    if fs::symlink_metadata(&logs).is_err() {
        fs::create_dir(&logs)?;
    }
    if !is_inside(root, "logs") {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "a pasta logs aponta para fora do cofre",
        ));
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let log = create_log(&logs, &format!("manual_{stamp}_{}", choice.command()))?;
    let child = command_for(program, root, choice)
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    // The monitor is waiting for exactly this.
    let _ = hand_over.send(child);
    Ok(receiver)
}

// Whether the entry, with every link followed, is still inside the vault.
fn is_inside(root: &Path, relative: &str) -> bool {
    match (
        fs::canonicalize(root),
        fs::canonicalize(root.join(relative)),
    ) {
        (Ok(root), Ok(entry)) => entry.starts_with(root),
        _ => false,
    }
}

// Always a new file: an existing one, or a link planted under the name, is never written to.
fn create_log(logs: &Path, stem: &str) -> io::Result<File> {
    for attempt in 0..100 {
        match File::create_new(logs.join(format!("{stem}_{attempt}.log"))) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            result => return result,
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Whether the command line holds its backup lock, or the web panel has just started a backup.
pub fn backup_running(root: &Path) -> bool {
    // Nothing is read through a link out of the vault.
    if !is_inside(root, "logs") {
        return false;
    }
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

// The age counts from the `started_at` the run recorded, and from the file's own time only when it
// records none, as `locks.py` and the web panel do. A copied or restored vault has new file times.
pub(crate) fn is_fresh(path: &Path) -> bool {
    recorded_start(path)
        .or_else(|| {
            fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .ok()
        })
        .is_some_and(|started| started.elapsed().map_or(true, |age| age <= STALE_AFTER))
}

fn recorded_start(path: &Path) -> Option<SystemTime> {
    // `locks.py` reads only JSON: what is merely YAML records nothing.
    let text = read_text(path).filter(|text| is_json(text))?;
    let record = parse_record(&text)?;
    let text = record["started_at"].as_str()?.replacen(' ', "T", 1);
    // Python reads `-00:00`, or no zone at all, as UTC.
    let text = text.strip_suffix("-00:00").unwrap_or(&text);
    let (micros, _) = parse_instant(text).or_else(|| parse_instant(&format!("{text}Z")))?;
    Some(UNIX_EPOCH + Duration::from_micros(u64::try_from(micros).unwrap_or(0)))
}

// Lock and status files are JSON, which is also YAML; PowerShell writes them with a byte order
// mark. Only a small plain file is read.
fn read_record(path: &Path) -> Option<Yaml> {
    parse_record(&read_text(path)?)
}

fn read_text(path: &Path) -> Option<String> {
    let entry = fs::symlink_metadata(path).ok()?;
    if !entry.is_file() || entry.len() > RECORD_SIZE_LIMIT {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    Some(text.trim_start_matches('\u{feff}').to_owned())
}

fn parse_record(text: &str) -> Option<Yaml> {
    yaml::load(text)?.into_iter().next()
}

fn is_json(text: &str) -> bool {
    Connection::open_in_memory()
        .and_then(|db| db.query_row("SELECT json_valid(?1)", [text], |row| row.get(0)))
        .unwrap_or(false)
}

fn says_backup_running(path: &Path) -> bool {
    read_record(path).is_some_and(|status| {
        status["status"].as_str() == Some("running")
            && status["command"]
                .as_str()
                .is_some_and(|command| BACKUP_COMMANDS.contains(&command))
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn test_root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("lvault-runner-unit-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("db")).expect("create disposable test root");
        fs::write(root.join("db/localvault.sqlite"), "").expect("synthetic index");
        root
    }

    #[test]
    fn a_record_that_is_only_yaml_is_aged_by_the_file_as_the_command_line_does() {
        let root = test_root("yaml-record");
        let lock = root.join("lock");
        for record in [
            "started_at: 2000-01-01T00:00:00Z",
            r#"{"started_at": "2000-01-01T00:00:00Z",}"#,
        ] {
            fs::write(&lock, record).expect("synthetic lock");
            assert!(is_fresh(&lock), "{record}");
        }
        fs::write(&lock, r#"{"started_at": "2000-01-01T00:00:00Z"}"#).expect("synthetic lock");
        assert!(!is_fresh(&lock));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn nothing_is_started_when_it_could_not_be_followed() {
        let root = test_root("monitor");
        let program = std::env::current_exe().expect("test executable");

        let launched = launch_with(&program, &root, BackupChoice::Verify, |_| {
            Err(io::Error::other("no thread"))
        });

        assert!(launched.is_err());
        // The log is opened right before the program starts, so neither happened.
        assert!(!root.join("logs").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_log_never_overwrites_an_existing_file() {
        let root = test_root("log");
        create_log(&root, "manual_1_verify")
            .expect("first log")
            .write_all(b"first")
            .expect("write the first log");

        create_log(&root, "manual_1_verify").expect("second log");

        let first = fs::read(root.join("manual_1_verify_0.log")).expect("first log");
        assert_eq!(first, b"first");
        assert!(root.join("manual_1_verify_1.log").is_file());
        let _ = fs::remove_dir_all(root);
    }
}
