use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lvault_desktop::dashboard::DashboardError;
use lvault_desktop::history::read_history;
use rusqlite::Connection;

static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let id = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("lvault-history-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&root).expect("create disposable test root");
        Self(root)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// The columns of `db.py` that the history reads.
fn create_index(root: &Path) -> Connection {
    let db = root.join("db").join("localvault.sqlite");
    std::fs::create_dir_all(db.parent().expect("database parent"))
        .expect("create database directory");
    let connection = Connection::open(db).expect("create synthetic index");
    connection
        .execute_batch(
            "CREATE TABLE backup_runs (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, source TEXT NOT NULL, mode TEXT NOT NULL,
                 started_at TEXT NOT NULL, finished_at TEXT,
                 status TEXT NOT NULL DEFAULT 'running',
                 imported_count INTEGER NOT NULL DEFAULT 0,
                 skipped_duplicates INTEGER NOT NULL DEFAULT 0,
                 failed_count INTEGER NOT NULL DEFAULT 0,
                 storage_added INTEGER NOT NULL DEFAULT 0, warnings TEXT, report_path TEXT
             );
             CREATE TABLE import_errors (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, run_id INTEGER, source TEXT, item_path TEXT,
                 error TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
             );",
        )
        .expect("create synthetic schema");
    connection
}

fn add_run(connection: &Connection, mode: &str, warnings: Option<&str>) {
    connection
        .execute(
            "INSERT INTO backup_runs (source, mode, started_at, warnings)
             VALUES ('gmail', ?1, '2026-01-02T03:04:05+00:00', ?2)",
            rusqlite::params![mode, warnings],
        )
        .expect("insert synthetic run");
}

#[test]
fn a_run_is_read_with_its_counts_and_warnings() {
    let root = TestRoot::new();
    let index = create_index(root.path());
    index
        .execute(
            "INSERT INTO backup_runs (source, mode, started_at, finished_at, status,
                 imported_count, skipped_duplicates, failed_count, storage_added, warnings)
             VALUES ('photos', 'takeout', '2026-01-02T03:04:05+00:00',
                 '2026-01-02T03:05:00+00:00', 'warning', 7, 3, 1, 2097152, ?1)",
            [r#"["Arquivo \"a\" não lido.", "C:\\pasta"]"#],
        )
        .expect("insert synthetic run");

    let history = read_history(root.path()).expect("read history");

    assert_eq!(history.runs.len(), 1);
    let run = &history.runs[0];
    assert_eq!(
        (run.source.as_str(), run.mode.as_str()),
        ("photos", "takeout")
    );
    assert_eq!(run.status, "warning");
    assert_eq!(run.started_at, "2026-01-02T03:04:05+00:00");
    assert_eq!(
        run.finished_at.as_deref(),
        Some("2026-01-02T03:05:00+00:00")
    );
    assert_eq!(
        (run.imported, run.duplicates, run.failed, run.storage_added),
        (7, 3, 1, 2_097_152)
    );
    assert_eq!(run.warnings, ["Arquivo \"a\" não lido.", "C:\\pasta"]);
}

#[test]
fn runs_are_the_fifty_newest_first() {
    let root = TestRoot::new();
    let index = create_index(root.path());
    for number in 1..=53 {
        add_run(&index, &format!("mode-{number}"), None);
    }

    let history = read_history(root.path()).expect("read history");

    assert_eq!(history.runs.len(), 50);
    assert_eq!(history.runs[0].mode, "mode-53");
    assert_eq!(history.runs[49].mode, "mode-4");
    assert_eq!(history.runs[0].finished_at, None);
    assert!(history.runs[0].warnings.is_empty());
}

#[test]
fn every_warning_is_kept_whole_and_unexpected_text_too() {
    let root = TestRoot::new();
    let index = create_index(root.path());
    let many = (0..23)
        .map(|number| format!("\"aviso {number}\""))
        .collect::<Vec<_>>()
        .join(",");
    add_run(&index, "plain", Some("texto solto: sem lista"));
    add_run(&index, "empty", Some("[]"));
    add_run(&index, "many", Some(&format!("[{many}]")));
    add_run(&index, "long", Some(&format!("[\"{}\"]", "é".repeat(600))));

    let runs = read_history(root.path()).expect("read history").runs;

    assert_eq!(runs[0].warnings, ["é".repeat(600)]);
    assert_eq!(runs[1].warnings.len(), 23);
    assert!(runs[2].warnings.is_empty());
    assert_eq!(runs[3].warnings, ["texto solto: sem lista"]);
}

#[test]
fn a_long_error_keeps_its_whole_path_and_message() {
    let root = TestRoot::new();
    let index = create_index(root.path());
    let item = format!("C:/{}fim.eml", "pasta/".repeat(200));
    let message = format!("{}causa real", "rastro ".repeat(200));
    index
        .execute(
            "INSERT INTO import_errors (source, item_path, error) VALUES ('gmail', ?1, ?2)",
            [&item, &message],
        )
        .expect("insert synthetic error");

    let errors = read_history(root.path()).expect("read history").errors;

    assert_eq!((&errors[0].item, &errors[0].error), (&item, &message));
}

#[test]
fn errors_are_the_hundred_newest_first_even_without_source_or_item() {
    let root = TestRoot::new();
    let index = create_index(root.path());
    for number in 1..=102 {
        index
            .execute(
                "INSERT INTO import_errors (source, item_path, error) VALUES ('gmail', 'a.eml', ?1)",
                [format!("falha {number}")],
            )
            .expect("insert synthetic error");
    }
    index
        .execute(
            "INSERT INTO import_errors (error) VALUES ('sem origem')",
            [],
        )
        .expect("insert synthetic error");

    let errors = read_history(root.path()).expect("read history").errors;

    assert_eq!(errors.len(), 100);
    assert_eq!(errors[0].error, "sem origem");
    assert_eq!(
        (errors[0].source.as_str(), errors[0].item.as_str()),
        ("", "")
    );
    assert_eq!(errors[1].error, "falha 102");
    assert_eq!(errors[1].source, "gmail");
    assert_eq!(errors[1].item, "a.eml");
}

#[test]
fn a_folder_without_an_index_is_an_error() {
    let root = TestRoot::new();

    assert_eq!(
        read_history(root.path()),
        Err(DashboardError::IndexUnavailable)
    );
}
