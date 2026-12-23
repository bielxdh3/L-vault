use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lvault_desktop::dashboard::read_dashboard;
use rusqlite::Connection;

static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let id = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("lvault-dashboard-{}-{id}", std::process::id()));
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
            "CREATE TABLE gmail_messages (eml_path TEXT);
             CREATE TABLE gmail_attachments (path TEXT);
             CREATE TABLE photo_items (path TEXT, media_type TEXT);
             CREATE TABLE files (
                 id INTEGER PRIMARY KEY,
                 path TEXT,
                 size INTEGER,
                 media_type TEXT,
                 source TEXT,
                 first_seen_at TEXT
             );",
        )
        .expect("create synthetic schema");
    connection
}

fn create_file(root: &Path, relative: &str) -> PathBuf {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().expect("synthetic file parent"))
        .expect("create synthetic file directory");
    std::fs::write(&path, b"synthetic").expect("write synthetic file");
    path
}

fn insert_file(
    connection: &Connection,
    path: &Path,
    size: i64,
    media_type: &str,
    source: &str,
    first_seen_at: &str,
) {
    connection
        .execute(
            "INSERT INTO files (path, size, media_type, source, first_seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (
                path.to_string_lossy().as_ref(),
                size,
                media_type,
                source,
                first_seen_at,
            ),
        )
        .expect("insert synthetic file row");
}

#[test]
fn dashboard_reads_existing_counts_and_filters_paths_to_the_selected_root() {
    let root = TestRoot::new();
    let connection = create_index(root.path());
    let email = create_file(root.path(), "vault/gmail/messages/synthetic.eml");
    let attachment = create_file(root.path(), "vault/gmail/attachments/synthetic.pdf");
    let photo = create_file(root.path(), "vault/fotos/imagens/synthetic.jpg");
    let video = create_file(root.path(), "vault/fotos/videos/synthetic.mp4");
    let generic = create_file(root.path(), "vault/manual/synthetic.txt");
    let takeout = create_file(root.path(), "inbox/google_takeout/synthetic.zip");
    let missing = root
        .path()
        .join("vault/gmail/messages/missing-synthetic.eml");
    let inside_but_unmanaged = create_file(root.path(), "config/outside-synthetic.txt");
    let outside_root = root.path().with_extension("outside-synthetic.txt");
    std::fs::write(&outside_root, b"synthetic").expect("write outside fixture");
    let email_value = email.to_string_lossy();
    let missing_value = missing.to_string_lossy();
    let attachment_value = attachment.to_string_lossy();
    let photo_value = photo.to_string_lossy();
    let video_value = video.to_string_lossy();

    connection
        .execute(
            "INSERT INTO gmail_messages (eml_path) VALUES (?1)",
            [email_value.as_ref()],
        )
        .expect("insert email path");
    connection
        .execute(
            "INSERT INTO gmail_messages (eml_path) VALUES (?1)",
            [missing_value.as_ref()],
        )
        .expect("insert missing email path");
    connection
        .execute(
            "INSERT INTO gmail_attachments (path) VALUES (?1)",
            [attachment_value.as_ref()],
        )
        .expect("insert attachment path");
    connection
        .execute(
            "INSERT INTO photo_items (path, media_type) VALUES (?1, 'photo')",
            [photo_value.as_ref()],
        )
        .expect("insert photo path");
    connection
        .execute(
            "INSERT INTO photo_items (path, media_type) VALUES (?1, 'video')",
            [video_value.as_ref()],
        )
        .expect("insert video path");

    insert_file(&connection, &email, 10, "email", "gmail_api", "2026-01-01");
    insert_file(
        &connection,
        &attachment,
        20,
        "file",
        "manual_import",
        "2026-01-02",
    );
    insert_file(
        &connection,
        &photo,
        30,
        "photo",
        "photos_takeout",
        "2026-01-03",
    );
    insert_file(
        &connection,
        &video,
        40,
        "video",
        "photos_takeout",
        "2026-01-04",
    );
    insert_file(
        &connection,
        &generic,
        5,
        "file",
        "manual_import",
        "2026-01-05",
    );
    insert_file(
        &connection,
        &takeout,
        50,
        "file",
        "source_sync_google_takeout",
        "2026-01-06",
    );
    insert_file(
        &connection,
        &missing,
        60,
        "email",
        "gmail_api",
        "2026-01-07",
    );
    insert_file(
        &connection,
        &inside_but_unmanaged,
        70,
        "file",
        "synthetic",
        "2026-01-08",
    );
    insert_file(
        &connection,
        &outside_root,
        80,
        "file",
        "synthetic",
        "2026-01-09",
    );
    drop(connection);

    let db_path = root.path().join("db/localvault.sqlite");
    let before = std::fs::read(&db_path).expect("read fixture database before dashboard load");
    let data = read_dashboard(root.path()).expect("read dashboard summary");
    let after = std::fs::read(&db_path).expect("read fixture database after dashboard load");

    assert_eq!(data.stats.emails, 1);
    assert_eq!(data.stats.attachments, 1);
    assert_eq!(data.stats.photos, 1);
    assert_eq!(data.stats.videos, 1);
    assert_eq!(data.stats.storage_bytes, 155);
    assert_eq!(data.stats.missing_files, 1);
    assert_eq!(
        data.recent_files
            .iter()
            .map(|file| file.name.as_str())
            .collect::<Vec<_>>(),
        [
            "missing-synthetic.eml",
            "synthetic.txt",
            "synthetic.mp4",
            "synthetic.jpg",
            "synthetic.pdf",
            "synthetic.eml"
        ]
    );
    assert!(!data.recent_files[0].exists);
    assert!(data.recent_files[1].exists);
    assert!(data.recent_files[2..].iter().all(|file| file.exists));
    assert_eq!(data.recent_files[0].source, "E-mail");
    assert_eq!(data.recent_files[1].source, "Arquivo");
    assert_eq!(data.recent_files[2].source, "Fotos");
    assert_eq!(data.recent_files[4].source, "E-mail");
    assert_eq!(
        before, after,
        "dashboard reads must not modify the vault index"
    );

    let _ = std::fs::remove_file(outside_root);
}

#[test]
fn dashboard_limits_recent_files_to_the_newest_twenty_five_vault_entries() {
    let root = TestRoot::new();
    let connection = create_index(root.path());

    for index in 0..30 {
        let name = format!("vault/files/synthetic-{index:02}.txt");
        let path = create_file(root.path(), &name);
        insert_file(
            &connection,
            &path,
            1,
            "file",
            "manual_import",
            &format!("2026-12-{index:02}"),
        );
    }
    drop(connection);

    let data = read_dashboard(root.path()).expect("read dashboard summary");

    assert_eq!(data.recent_files.len(), 25);
    assert_eq!(data.recent_files[0].name, "synthetic-29.txt");
    assert_eq!(data.recent_files[24].name, "synthetic-05.txt");
}

#[test]
fn dashboard_does_not_create_a_missing_index() {
    let root = TestRoot::new();

    assert!(read_dashboard(root.path()).is_err());
    assert!(!root.path().join("db/localvault.sqlite").exists());
}
