use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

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

    let allowed_roots = [vault_root.as_deref(), takeout_inbox.as_deref()];
    let emails = count_existing_paths(
        read_paths(&connection, "SELECT eml_path FROM gmail_messages")?,
        &root,
        &allowed_roots,
    );
    let attachments = count_existing_paths(
        read_paths(&connection, "SELECT path FROM gmail_attachments")?,
        &root,
        &allowed_roots,
    );
    let photos = count_existing_paths(
        read_typed_paths(&connection, "photo")?,
        &root,
        &allowed_roots,
    );
    let videos = count_existing_paths(
        read_typed_paths(&connection, "video")?,
        &root,
        &allowed_roots,
    );

    let mut storage_bytes = 0_i128;
    let mut missing_files = 0_u64;
    {
        let mut statement = connection
            .prepare("SELECT path, size FROM files")
            .map_err(|_| DashboardError::IndexUnreadable)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                ))
            })
            .map_err(|_| DashboardError::IndexUnreadable)?;

        for row in rows {
            let (path, size) = row.map_err(|_| DashboardError::IndexUnreadable)?;
            if let Some(path) = allowed_index_path(&root, path.as_deref(), &allowed_roots) {
                if path.exists() {
                    storage_bytes = storage_bytes.saturating_add(i128::from(size.unwrap_or(0)));
                } else {
                    missing_files += 1;
                }
            }
        }
    }

    let recent_files = read_recent_files(&connection, &root, vault_root.as_deref())?;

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

fn read_recent_files(
    connection: &Connection,
    root: &Path,
    vault_root: Option<&Path>,
) -> Result<Vec<DashboardFile>, DashboardError> {
    let mut statement = connection
        .prepare(
            "SELECT path, size, media_type, source FROM files
             ORDER BY first_seen_at DESC, id DESC LIMIT ?1",
        )
        .map_err(|_| DashboardError::IndexUnreadable)?;
    let rows = statement
        .query_map([RECENT_FILE_LIMIT as i64], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })
        .map_err(|_| DashboardError::IndexUnreadable)?;

    let mut recent = Vec::new();
    for row in rows {
        let (path, size, media_type, source) = row.map_err(|_| DashboardError::IndexUnreadable)?;
        let Some(path_value) = path.as_deref() else {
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
