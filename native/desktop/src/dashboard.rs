use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, Row};

const RECENT_FILE_LIMIT: usize = 25;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DashboardData {
    pub stats: DashboardStats,
    pub recent_files: Vec<DashboardFile>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DashboardStats {
    pub emails: u64,
    pub attachments: u64,
    pub photos: u64,
    pub videos: u64,
    pub storage_bytes: i128,
    pub missing_files: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DashboardFile {
    pub name: String,
    pub source: String,
    pub media_type: String,
    pub size_bytes: i64,
    pub exists: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DashboardError {
    RootUnavailable,
    IndexUnavailable,
    IndexUnreadable,
}

pub fn read_dashboard(root: &Path) -> Result<DashboardData, DashboardError> {
    read_dashboard_with(root, || {})
}

// `between_queries` lets the regression test commit a write in the middle of a refresh.
fn read_dashboard_with(
    root: &Path,
    between_queries: impl FnOnce(),
) -> Result<DashboardData, DashboardError> {
    let root = fs::canonicalize(root).map_err(|_| DashboardError::RootUnavailable)?;
    if !root.is_dir() {
        return Err(DashboardError::RootUnavailable);
    }

    let database_path = fs::canonicalize(root.join("db/localvault.sqlite"))
        .map_err(|_| DashboardError::IndexUnavailable)?;
    if !database_path.starts_with(&root) || !database_path.is_file() {
        return Err(DashboardError::IndexUnavailable);
    }

    let connection = Connection::open_with_flags(
        database_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| DashboardError::IndexUnreadable)?;

    let vault_root =
        canonicalize_allow_missing(&root.join("vault")).filter(|path| path.starts_with(&root));
    let takeout_inbox = canonicalize_allow_missing(&root.join("inbox/google_takeout"))
        .filter(|path| path.starts_with(&root));

    // One read transaction, so every query sees the same WAL snapshot.
    let snapshot = connection
        .unchecked_transaction()
        .map_err(|_| DashboardError::IndexUnreadable)?;
    let email_paths = read_paths(&snapshot, "SELECT eml_path FROM gmail_messages")?;
    let attachment_paths = read_paths(&snapshot, "SELECT path FROM gmail_attachments")?;
    let photo_paths = read_typed_paths(&snapshot, "photo")?;
    let video_paths = read_typed_paths(&snapshot, "video")?;
    between_queries();
    let file_sizes = read_file_sizes(&snapshot)?;
    let recent_files = read_recent_files(&snapshot, &root, vault_root.as_deref())?;
    // Release the snapshot before touching the filesystem, so checkpoints are not held back.
    drop(snapshot);

    let allowed_roots = [vault_root.as_deref(), takeout_inbox.as_deref()];
    let emails = count_existing_paths(email_paths, &root, &allowed_roots);
    let attachments = count_existing_paths(attachment_paths, &root, &allowed_roots);
    let photos = count_existing_paths(photo_paths, &root, &allowed_roots);
    let videos = count_existing_paths(video_paths, &root, &allowed_roots);

    let mut storage_bytes = 0_i128;
    let mut missing_files = 0_u64;
    for (path, size) in file_sizes {
        if let Some(path) = allowed_index_path(&root, path.as_deref(), &allowed_roots) {
            if path.exists() {
                storage_bytes = storage_bytes.saturating_add(i128::from(size.unwrap_or(0)));
            } else {
                missing_files += 1;
            }
        }
    }

    Ok(DashboardData {
        stats: DashboardStats {
            emails,
            attachments,
            photos,
            videos,
            storage_bytes,
            missing_files,
        },
        recent_files,
    })
}

fn read_paths(connection: &Connection, query: &str) -> Result<Vec<Option<String>>, DashboardError> {
    let mut statement = connection
        .prepare(query)
        .map_err(|_| DashboardError::IndexUnreadable)?;
    let rows = statement
        .query_map([], |row| row.get::<_, Option<String>>(0))
        .map_err(|_| DashboardError::IndexUnreadable)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| DashboardError::IndexUnreadable)
}

fn read_typed_paths(
    connection: &Connection,
    media_type: &str,
) -> Result<Vec<Option<String>>, DashboardError> {
    let mut statement = connection
        .prepare("SELECT path FROM photo_items WHERE media_type = ?1")
        .map_err(|_| DashboardError::IndexUnreadable)?;
    let rows = statement
        .query_map([media_type], |row| row.get::<_, Option<String>>(0))
        .map_err(|_| DashboardError::IndexUnreadable)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| DashboardError::IndexUnreadable)
}

fn count_existing_paths(
    paths: Vec<Option<String>>,
    root: &Path,
    allowed_roots: &[Option<&Path>],
) -> u64 {
    paths
        .into_iter()
        .filter_map(|path| allowed_index_path(root, path.as_deref(), allowed_roots))
        .filter(|path| path.exists())
        .count() as u64
}

fn allowed_index_path(
    root: &Path,
    value: Option<&str>,
    allowed_roots: &[Option<&Path>],
) -> Option<PathBuf> {
    let value = Path::new(value?);
    if !value.is_absolute() {
        return None;
    }

    let resolved = canonicalize_allow_missing(value)?;
    if !resolved.starts_with(root) {
        return None;
    }

    allowed_roots
        .iter()
        .flatten()
        .any(|allowed_root| resolved.starts_with(allowed_root))
        .then_some(resolved)
}

fn read_file_sizes(
    connection: &Connection,
) -> Result<Vec<(Option<String>, Option<i64>)>, DashboardError> {
    let mut statement = connection
        .prepare("SELECT path, size FROM files")
        .map_err(|_| DashboardError::IndexUnreadable)?;
    let rows = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(|_| DashboardError::IndexUnreadable)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| DashboardError::IndexUnreadable)
}

// Streams the ordered rows and stops at the limit, so the rest of the index is never copied.
fn read_recent_files(
    connection: &Connection,
    root: &Path,
    vault_root: Option<&Path>,
) -> Result<Vec<DashboardFile>, DashboardError> {
    let mut statement = connection
        .prepare(
            "SELECT path, size, media_type, source FROM files
             ORDER BY first_seen_at DESC, id DESC",
        )
        .map_err(|_| DashboardError::IndexUnreadable)?;
    let mut rows = statement
        .query([])
        .map_err(|_| DashboardError::IndexUnreadable)?;

    let mut recent = Vec::new();
    // Limit after filtering: the newest index rows may all be outside the vault.
    while recent.len() < RECENT_FILE_LIMIT {
        let Some(row) = rows.next().map_err(|_| DashboardError::IndexUnreadable)? else {
            break;
        };
        let (path_value, size, media_type, source) = recent_row(row)?;
        let Some(path_value) = path_value.as_deref() else {
            continue;
        };
        let Some(path) = allowed_index_path(root, Some(path_value), &[vault_root]) else {
            continue;
        };
        let Some(name) = path.file_name() else {
            continue;
        };

        recent.push(DashboardFile {
            name: name.to_string_lossy().into_owned(),
            source: source_label(source.as_deref(), media_type.as_deref(), path_value),
            media_type: media_type.unwrap_or_else(|| "file".to_owned()),
            size_bytes: size.unwrap_or(0),
            exists: path.exists(),
        });
    }
    Ok(recent)
}

type RecentRow = (Option<String>, Option<i64>, Option<String>, Option<String>);

fn recent_row(row: &Row<'_>) -> Result<RecentRow, DashboardError> {
    let read = || -> rusqlite::Result<RecentRow> {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
    };
    read().map_err(|_| DashboardError::IndexUnreadable)
}

fn source_label(source: Option<&str>, media_type: Option<&str>, path: &str) -> String {
    let source = source.unwrap_or_default().to_lowercase();
    let media_type = media_type.unwrap_or_default().to_lowercase();
    let path = path.to_lowercase();
    if source.contains("gmail") || media_type == "email" || path.contains("gmail") {
        "E-mail".to_owned()
    } else if source.contains("photo")
        || source.contains("photos")
        || matches!(media_type.as_str(), "photo" | "video")
    {
        "Fotos".to_owned()
    } else {
        "Arquivo".to_owned()
    }
}

fn canonicalize_allow_missing(path: &Path) -> Option<PathBuf> {
    let mut ancestor = path;
    let mut missing = Vec::<OsString>::new();

    loop {
        if let Ok(mut resolved) = fs::canonicalize(ancestor) {
            for component in missing.iter().rev() {
                resolved.push(component);
            }
            return Some(resolved);
        }

        missing.push(ancestor.file_name()?.to_os_string());
        ancestor = ancestor.parent()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> (PathBuf, Connection) {
        let root = std::env::temp_dir().join(format!("lvault-{name}-{}", std::process::id()));
        fs::create_dir_all(root.join("db")).expect("create database directory");
        fs::create_dir_all(root.join("vault")).expect("create vault directory");
        let writer = Connection::open(root.join("db/localvault.sqlite")).expect("create index");
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE gmail_messages (eml_path TEXT);
                 CREATE TABLE gmail_attachments (path TEXT);
                 CREATE TABLE photo_items (path TEXT, media_type TEXT);
                 CREATE TABLE files (id INTEGER PRIMARY KEY, path TEXT, size INTEGER,
                     media_type TEXT, source TEXT, first_seen_at TEXT);",
            )
            .expect("create synthetic schema");
        (root, writer)
    }

    #[test]
    fn newer_inbox_rows_do_not_hide_vault_files_from_the_recent_list() {
        let (root, writer) = fixture("recent");
        let canonical = fs::canonicalize(&root).expect("canonical root");
        let insert = |relative: String, seen: &str| {
            let path = canonical.join(relative);
            writer
                .execute(
                    "INSERT INTO files (path, first_seen_at) VALUES (?1, ?2)",
                    [path.to_string_lossy().as_ref(), seen],
                )
                .expect("insert file");
        };
        for index in 0..=RECENT_FILE_LIMIT {
            insert(format!("vault/{index}.jpg"), "2026-01-01");
        }
        for index in 0..RECENT_FILE_LIMIT {
            insert(format!("inbox/google_takeout/{index}.jpg"), "2026-02-01");
        }
        // Older than the 25th eligible row and undecodable: reading past the limit fails.
        writer
            .execute(
                "INSERT INTO files (path, source, first_seen_at) VALUES (?1, x'00', '2025-01-01')",
                [canonical
                    .join("vault/unread.jpg")
                    .to_string_lossy()
                    .as_ref()],
            )
            .expect("insert unreadable row");
        let data = read_dashboard(&root);
        drop(writer);
        let _ = fs::remove_dir_all(&root);

        let names: Vec<_> = data
            .expect("refresh")
            .recent_files
            .into_iter()
            .map(|file| file.name)
            .collect();
        let newest_vault: Vec<_> = (1..=RECENT_FILE_LIMIT)
            .rev()
            .map(|index| format!("{index}.jpg"))
            .collect();
        assert_eq!(names, newest_vault);
    }

    #[test]
    fn import_committed_during_a_refresh_does_not_mix_snapshots() {
        let (root, writer) = fixture("snapshot");
        let photo = root.join("vault/synthetic.jpg");
        fs::write(&photo, b"synthetic").expect("write synthetic file");

        // The writer stores canonical paths, as the reader compares against the canonical root.
        let photo = fs::canonicalize(photo).expect("canonical photo path");
        let during = read_dashboard_with(&root, || {
            let import = writer.unchecked_transaction().expect("begin import");
            let value = photo.to_string_lossy();
            import
                .execute(
                    "INSERT INTO photo_items VALUES (?1, 'photo')",
                    [value.as_ref()],
                )
                .expect("insert photo");
            import
                .execute(
                    "INSERT INTO files (path, size, media_type) VALUES (?1, 9, 'photo')",
                    [value.as_ref()],
                )
                .expect("insert file");
            import.commit().expect("commit import");
        });
        let after = read_dashboard(&root);
        drop(writer);
        let _ = fs::remove_dir_all(&root);

        assert_eq!(
            during.expect("refresh during import"),
            DashboardData::default()
        );
        let after = after.expect("refresh after import");
        assert_eq!(after.stats.photos, 1);
        assert_eq!(after.stats.storage_bytes, 9);
        assert_eq!(after.recent_files.len(), 1);
    }
}
