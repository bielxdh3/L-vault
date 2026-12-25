use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use lvault_desktop::runner::{BackupChoice, backup_running, command_for, find_program, launch};

struct Root(PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("lvault-runner-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("logs")).expect("create disposable test root");
        Self(path)
    }

    fn write(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().expect("parent")).expect("create synthetic folder");
        fs::write(&path, text).expect("write synthetic file");
        path
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn age(path: &Path, hours: u64) {
    File::options()
        .write(true)
        .open(path)
        .expect("open synthetic file")
        .set_modified(SystemTime::now() - Duration::from_secs(hours * 3600))
        .expect("age synthetic file");
}

#[test]
fn choices_are_the_web_buttons() {
    assert_eq!(
        BackupChoice::ALL.map(BackupChoice::command),
        [
            "photos-ingest-takeout",
            "backup-gmail-api",
            "daily-backup",
            "verify"
        ]
    );
    assert_eq!(BackupChoice::DASHBOARD, BackupChoice::ALL[..3]);
    assert!(!BackupChoice::Verify.is_backup());
    assert!(
        BackupChoice::DASHBOARD
            .iter()
            .all(|choice| choice.is_backup())
    );
}

#[test]
fn the_program_gets_the_command_and_the_vault_without_a_shell() {
    let root = Path::new("vault with spaces & symbols");
    let command = command_for(Path::new("localvault"), root, BackupChoice::Gmail);

    assert_eq!(command.get_program(), OsStr::new("localvault"));
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        [
            OsStr::new("backup-gmail-api"),
            OsStr::new("--root"),
            root.as_os_str()
        ]
    );
    assert_eq!(command.get_current_dir(), Some(root));
    assert!(command.get_envs().any(|(name, value)| {
        name == OsStr::new("PYTHONIOENCODING") && value == Some(OsStr::new("utf-8"))
    }));
    assert!(command.get_envs().any(|(name, value)| {
        name == OsStr::new("NoDefaultCurrentDirectoryInExePath") && value == Some(OsStr::new("1"))
    }));
}

const INSTALLED: &str = if cfg!(windows) {
    ".venv/Scripts/localvault.exe"
} else {
    ".venv/bin/localvault"
};
const NAME: &str = if cfg!(windows) {
    "localvault.exe"
} else {
    "localvault"
};

#[test]
fn the_command_line_is_the_configured_one_then_the_paths_then_the_apps() {
    let root = Root::new("program");
    let on_path = root.write(&format!("tools/{NAME}"), "");
    let system_path = Some(root.0.join("tools").into_os_string());
    root.write(&format!("repo/{INSTALLED}"), "");
    let built = root
        .0
        .join("repo")
        .join("native/desktop/target/release/lvault-desktop.exe");
    let configured = root.0.join("chosen-cli");

    assert_eq!(
        find_program(
            Some(configured.clone().into_os_string()),
            system_path.clone(),
            Some(&built)
        ),
        Some(configured)
    );
    assert_eq!(
        find_program(Some(OsString::new()), system_path, Some(&built)),
        Some(on_path)
    );
    let installed = find_program(None, None, Some(&built)).expect("installed with the app");
    assert!(installed.starts_with(root.0.join("repo")));
    // It is shown for confirmation, so Windows must not get both kinds of separator.
    if cfg!(windows) {
        let shown = installed.to_string_lossy().into_owned();
        assert!(
            !shown.contains(".venv/") && !shown.contains("Scripts/"),
            "{shown}"
        );
    }

    root.write(&format!("app/{INSTALLED}"), "");
    let beside = root.0.join("app").join("lvault-desktop.exe");
    assert!(
        find_program(None, None, Some(&beside))
            .is_some_and(|program| program.starts_with(root.0.join("app")))
    );
}

#[test]
fn relative_entries_and_other_parents_of_the_app_are_never_searched() {
    let root = Root::new("untrusted");
    root.write(INSTALLED, "");

    assert_eq!(
        find_program(Some(OsString::from(INSTALLED)), None, None),
        None
    );
    let relative = std::env::join_paths(["", ".", ".venv/Scripts", ".venv/bin"]).expect("path");
    assert_eq!(find_program(None, Some(relative), None), None);
    // A folder above the app that is not the source tree may be writable by others.
    let elsewhere = root.0.join("programs/lvault/lvault-desktop.exe");
    assert_eq!(find_program(None, None, Some(&elsewhere)), None);
}

#[test]
fn a_folder_without_an_index_is_never_launched_on() {
    let root = Root::new("no-index");
    let program = std::env::current_exe().expect("test executable");

    assert!(launch(&program, &root.0, BackupChoice::Verify).is_err());
    assert_eq!(fs::read_dir(root.0.join("logs")).expect("logs").count(), 0);
}

#[test]
fn a_launch_reports_the_exit_code_and_keeps_the_output_in_the_vault_logs() {
    let root = Root::new("launch");
    root.write("db/localvault.sqlite", "");
    // This test binary rejects `--root`, so it stands for a command that fails at once.
    let program = std::env::current_exe().expect("test executable");

    let done = launch(&program, &root.0, BackupChoice::Verify).expect("start the program");
    let code = done
        .recv_timeout(Duration::from_secs(60))
        .expect("the program ends");

    assert!(code.is_some_and(|code| code != 0), "exit code: {code:?}");
    let logs: Vec<_> = fs::read_dir(root.0.join("logs"))
        .expect("logs")
        .map(|entry| entry.expect("log entry").path())
        .collect();
    assert_eq!(logs.len(), 1);
    assert!(logs[0].to_string_lossy().ends_with("_verify_0.log"));
    assert!(!fs::read(&logs[0]).expect("read log").is_empty());
}

#[test]
fn a_missing_program_is_an_error() {
    let root = Root::new("missing-program");
    root.write("db/localvault.sqlite", "");

    assert!(launch(&root.0.join("nothing-here"), &root.0, BackupChoice::Gmail).is_err());
}

#[test]
fn a_fresh_lock_means_a_backup_is_running_and_a_stale_one_does_not() {
    let root = Root::new("lock");
    assert!(!backup_running(&root.0));

    let lock = root.write("logs/localvault_backup.lock", "{}");
    assert!(backup_running(&root.0));

    age(&lock, 13);
    assert!(!backup_running(&root.0));
}

#[test]
fn a_backup_started_by_the_web_panel_counts_while_fresh() {
    let root = Root::new("status");
    root.write(
        "logs/manual_20260101_000000_verify.json",
        r#"{"command":"verify","status":"running"}"#,
    );
    root.write(
        "logs/manual_20260101_000001_daily-backup.json",
        r#"{"command":"daily-backup","status":"finished","exit_code":0}"#,
    );
    assert!(!backup_running(&root.0));

    let status = root.write(
        "logs/manual_20260101_000002_backup-gmail-api.json",
        "\u{feff}{\"command\":\"backup-gmail-api\",\"status\":\"running\",\"started_at\":\"x\"}\r\n",
    );
    assert!(backup_running(&root.0));

    age(&status, 13);
    assert!(!backup_running(&root.0));
}

fn link_folder(target: &Path, link: &Path) {
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(target, link).expect("link a synthetic folder");
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("link a synthetic folder");
}

#[test]
fn logs_or_index_linked_out_of_the_vault_are_neither_written_nor_read() {
    let outside = Root::new("outside");
    outside.write("logs/localvault_backup.lock", "{}");
    outside.write("db/localvault.sqlite", "");
    let program = std::env::current_exe().expect("test executable");

    let linked_logs = Root::new("linked-logs");
    fs::remove_dir(linked_logs.0.join("logs")).expect("make room for the link");
    linked_logs.write("db/localvault.sqlite", "");
    link_folder(&outside.0.join("logs"), &linked_logs.0.join("logs"));
    assert!(launch(&program, &linked_logs.0, BackupChoice::Verify).is_err());
    assert!(!backup_running(&linked_logs.0));

    let linked_index = Root::new("linked-index");
    link_folder(&outside.0.join("db"), &linked_index.0.join("db"));
    assert!(launch(&program, &linked_index.0, BackupChoice::Verify).is_err());

    assert_eq!(
        fs::read_dir(outside.0.join("logs")).expect("logs").count(),
        1
    );
}

#[test]
fn the_start_a_run_recorded_counts_more_than_the_file_time() {
    // A copied vault: the file is new, the run it records is not.
    for old in [
        "2020-01-01T00:00:00.123456+00:00",
        "2020-01-01 00:00:00",
        "2020-01-01T00:00:00-00:00",
        "2020-01-01T00:00:00.1234567-03:00",
    ] {
        let root = Root::new("copied");
        root.write(
            "logs/localvault_backup.lock",
            &format!(r#"{{"pid":1,"started_at":"{old}"}}"#),
        );
        root.write(
            "logs/manual_20260101_000000_daily-backup.json",
            &format!(r#"{{"command":"daily-backup","status":"running","started_at":"{old}"}}"#),
        );
        assert!(!backup_running(&root.0), "{old}");
    }

    // As `locks.py`, a start still to come is not stale, whatever the file time says.
    let root = Root::new("recorded");
    let lock = root.write(
        "logs/localvault_backup.lock",
        r#"{"pid":1,"started_at":"2099-01-01T00:00:00+00:00"}"#,
    );
    age(&lock, 13);
    assert!(backup_running(&root.0));
}
