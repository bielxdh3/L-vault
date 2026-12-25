use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lvault_desktop::health::{Evidence, HealthData, LockState, read_health};
use rusqlite::Connection;

static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let id = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("lvault-health-{}-{id}", std::process::id()));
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

fn create_index(root: &Path) -> Connection {
    let db = root.join("db").join("localvault.sqlite");
    std::fs::create_dir_all(db.parent().expect("database parent"))
        .expect("create database directory");
    let connection = Connection::open(db).expect("create synthetic index");
    connection
        .execute_batch(
            "CREATE TABLE files (id INTEGER PRIMARY KEY, path TEXT, size INTEGER, source TEXT);
             CREATE TABLE backup_runs (
                 id INTEGER PRIMARY KEY, source TEXT, mode TEXT, status TEXT,
                 started_at TEXT, finished_at TEXT
             );
             CREATE TABLE backup_manifests (run_id INTEGER PRIMARY KEY);
             CREATE TABLE import_errors (id INTEGER PRIMARY KEY, created_at TEXT);
             CREATE TABLE duplicate_groups (id INTEGER PRIMARY KEY, total_size INTEGER);
             CREATE TABLE duplicate_files (group_id INTEGER, file_id INTEGER);",
        )
        .expect("create synthetic schema");
    connection
}

fn write(root: &Path, relative: &str, contents: &str) -> PathBuf {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().expect("synthetic file parent"))
        .expect("create synthetic file directory");
    std::fs::write(&path, contents).expect("write synthetic file");
    path
}

// Inserts a run that started and finished at `now` shifted by `offset`, in the Python ISO format.
fn add_run(connection: &Connection, source: &str, mode: &str, status: &str, offset: &str) -> i64 {
    connection
        .execute(
            "INSERT INTO backup_runs (source, mode, status, started_at, finished_at)
             VALUES (?1, ?2, ?3,
                 strftime('%Y-%m-%dT%H:%M:%S+00:00', 'now', ?4),
                 strftime('%Y-%m-%dT%H:%M:%S+00:00', 'now', ?4))",
            [source, mode, status, offset],
        )
        .expect("insert synthetic run");
    connection.last_insert_rowid()
}

fn check(health: &HealthData, name: &str) -> bool {
    health
        .checks()
        .into_iter()
        .find(|check| check.name == name)
        .unwrap_or_else(|| panic!("missing check {name}"))
        .ok
}

#[test]
fn fresh_backup_and_verification_are_current() {
    let root = TestRoot::new();
    let index = create_index(root.path());
    let backup = add_run(&index, "localvault", "daily_backup", "ok", "-1 day");
    index
        .execute("INSERT INTO backup_manifests VALUES (?1)", [backup])
        .expect("insert manifest");
    add_run(&index, "vault", "verify_full", "ok", "-2 days");

    let health = read_health(root.path()).expect("read synthetic health");

    assert_eq!(health.daily_backup, Evidence::Current);
    assert_eq!(health.full_verification, Evidence::Current);
    assert_eq!(health.lock, LockState::Clear);
    assert_eq!(health.temp_files, Some(0));
    assert!(check(&health, "Último backup"));
    assert!(check(&health, "Verificação completa"));
    assert!(check(&health, "Índice do cofre"));
    assert!(check(&health, "Lock de backup"));
}

#[test]
fn evidence_is_never_current_without_proof() {
    let cases = [
        ("ok", "-31 days", true, Evidence::Stale),
        ("ok", "+1 day", true, Evidence::Failed),
        ("ok", "-1 day", false, Evidence::Missing),
        ("warning", "-1 day", true, Evidence::Failed),
        ("running", "-1 day", true, Evidence::Unknown),
    ];
    for (status, offset, sealed, expected) in cases {
        let root = TestRoot::new();
        let index = create_index(root.path());
        let run = add_run(&index, "localvault", "daily_backup", status, offset);
        if sealed {
            index
                .execute("INSERT INTO backup_manifests VALUES (?1)", [run])
                .expect("insert manifest");
        }

        let health = read_health(root.path()).expect("read synthetic health");

        assert_eq!(health.daily_backup, expected, "{status} {offset} {sealed}");
        assert_eq!(health.full_verification, Evidence::Missing);
        assert!(!check(&health, "Último backup"));
    }
}

#[test]
fn a_timestamp_without_time_zone_is_not_trusted() {
    let root = TestRoot::new();
    let index = create_index(root.path());
    index
        .execute_batch(
            "INSERT INTO backup_runs (source, mode, status, started_at, finished_at)
             VALUES ('vault', 'verify_full', 'ok', datetime('now'), datetime('now'));",
        )
        .expect("insert naive run");

    let health = read_health(root.path()).expect("read synthetic health");

    assert_eq!(health.full_verification, Evidence::Unknown);
}

#[test]
fn counts_missing_files_duplicates_errors_and_stale_runs() {
    let root = TestRoot::new();
    let index = create_index(root.path());
    let present = write(root.path(), "vault/a.txt", "synthetic");
    let outside = std::env::temp_dir().join("lvault-health-outside.txt");
    for (path, size) in [
        (present, 100),
        (root.path().join("vault/gone.txt"), 40),
        (outside, 7),
    ] {
        index
            .execute(
                "INSERT INTO files (path, size) VALUES (?1, ?2)",
                rusqlite::params![path.to_string_lossy(), size],
            )
            .expect("insert file");
    }
    index
        .execute_batch(
            "INSERT INTO duplicate_groups VALUES (1, 200);
             INSERT INTO duplicate_files VALUES (1, 1);
             INSERT INTO import_errors (created_at) VALUES (datetime('now', '-1 day'));
             INSERT INTO import_errors (created_at) VALUES (datetime('now', '-8 days'));",
        )
        .expect("insert indicators");
    add_run(&index, "gmail", "api", "running", "-13 hours");
    add_run(&index, "gmail", "api", "running", "-1 hour");
    add_run(&index, "gmail", "api", "interrupted", "-1 hour");

    let health = read_health(root.path()).expect("read synthetic health");

    assert_eq!(health.indexed_files, 3);
    assert_eq!(health.indexed_bytes, 147);
    assert_eq!(health.missing_files, 1);
    assert_eq!(health.unchecked_files, 1);
    assert_eq!(health.duplicate_groups, 1);
    assert_eq!(health.duplicate_bytes, 100);
    assert_eq!(health.import_errors, 1);
    assert_eq!(health.stale_runs, 2);
    assert!(!check(&health, "Índice do cofre"));
}

#[test]
fn reports_temporary_files_and_backup_lock_age() {
    let root = TestRoot::new();
    create_index(root.path());
    write(root.path(), "vault/.localvault_tmp_synthetic.part", "");
    write(root.path(), "reports/.localvault_tmp_other.part", "");
    write(
        root.path(),
        "logs/localvault_backup.lock",
        "{\"pid\": 1, \"started_at\": \"2000-01-01T00:00:00+00:00\"}",
    );

    let health = read_health(root.path()).expect("read synthetic health");

    assert_eq!(health.temp_files, Some(2));
    assert_eq!(health.lock, LockState::Stale);
    assert!(!check(&health, "Arquivos temporários"));
    assert!(!check(&health, "Lock de backup"));

    write(root.path(), "logs/localvault_backup.lock", "not json");
    let health = read_health(root.path()).expect("read synthetic health");
    assert_eq!(
        health.lock,
        LockState::Active,
        "falls back to the file time"
    );
}

// `|` is not allowed in a Windows file name, so the lookup fails with an error that is not
// "not found" and the file cannot be called missing.
#[cfg(windows)]
#[test]
fn an_indexed_path_that_cannot_be_looked_up_is_not_counted_as_missing() {
    let root = TestRoot::new();
    let index = create_index(root.path());
    write(root.path(), "vault/present.txt", "synthetic");
    index
        .execute(
            "INSERT INTO files (path, size) VALUES (?1, 1)",
            [root.path().join("vault/a|b.txt").to_string_lossy()],
        )
        .expect("insert file");

    let health = read_health(root.path()).expect("read synthetic health");

    assert_eq!(health.missing_files, 0);
    assert_eq!(health.unchecked_files, 1);
    assert!(!check(&health, "Índice do cofre"));
}

#[test]
fn free_space_uses_the_configured_minimum_and_fails_closed() {
    let root = TestRoot::new();
    create_index(root.path());

    let health = read_health(root.path()).expect("read synthetic health");
    assert_eq!(health.minimum_free_gb, Some(20.0));

    for (config, expected, enough) in [
        ("safety:\n  minimum_free_gb: 1000000000\n", Some(1e9), false),
        ("safety: {minimum_free_gb: 1000000000}\n", Some(1e9), false),
        ("safety: {minimum_free_gb: 0}\n", Some(0.0), true),
        (
            "safety:\n  minimum_free_gb: '0.5'  # GiB\n",
            Some(0.5),
            true,
        ),
        (
            "viewer:\n  port: 1\nsafety:\n  hash_algorithm: sha256\n",
            Some(20.0),
            true,
        ),
        ("# only a comment\n", Some(20.0), true),
        ("safety: [\n", None, false),
        ("safety:\n  minimum_free_gb: many\n", None, false),
        ("safety:\n", None, false),
    ] {
        write(root.path(), "config/config.yaml", config);
        let health = read_health(root.path()).expect("read synthetic health");
        assert_eq!(health.minimum_free_gb, expected, "{config}");
        // The default of 20 GiB depends on the disk running the test.
        if expected != Some(20.0) {
            assert_eq!(check(&health, "Espaço livre"), enough, "{config}");
        }
    }
}

#[test]
fn a_missing_index_is_an_error_and_is_not_created() {
    let root = TestRoot::new();

    assert!(read_health(root.path()).is_err());
    assert!(!root.path().join("db").exists());
}

#[test]
fn indexed_files_are_totalled_by_origin() {
    let root = TestRoot::new();
    let index = create_index(root.path());
    index
        .execute_batch(
            "INSERT INTO files (size, source) VALUES (10, 'gmail_api');
             INSERT INTO files (size, source) VALUES (NULL, 'gmail_api');
             INSERT INTO files (size, source) VALUES (7, NULL);",
        )
        .expect("insert files");

    let health = read_health(root.path()).expect("read synthetic health");

    let totals: Vec<_> = health
        .sources
        .iter()
        .map(|total| (total.source.as_str(), total.files, total.bytes))
        .collect();
    assert_eq!(totals, [("gmail_api", 2, 10), ("unknown", 1, 7)]);
}

#[test]
fn the_lock_is_aged_as_the_command_line_ages_it() {
    let root = TestRoot::new();
    create_index(root.path());
    // Not a date for `locks.py`, which then goes by the file time: this file is new.
    write(
        root.path(),
        "logs/localvault_backup.lock",
        r#"{"pid": 1, "started_at": "2000000"}"#,
    );

    let health = read_health(root.path()).expect("read synthetic health");

    assert_eq!(health.lock, LockState::Active);
}
