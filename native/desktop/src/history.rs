//! Read-only port of the run and error history behind the web `/backups` and `/reports` pages.

use std::path::Path;

use rusqlite::Row;
use yaml_rust2::{Yaml, YamlLoader};

use crate::dashboard::{DashboardError, open_index};

/// The backups screen lists fewer runs than the reports, as the web pages do.
pub const RECENT_RUN_LIMIT: usize = 20;
const RUN_LIMIT: usize = 50;
const ERROR_LIMIT: usize = 100;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HistoryData {
    pub runs: Vec<HistoryRun>,
    pub errors: Vec<HistoryError>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HistoryRun {
    pub id: i64,
    pub source: String,
    pub mode: String,
    pub status: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub imported: i64,
    pub duplicates: i64,
    pub failed: i64,
    pub storage_added: i64,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HistoryError {
    pub source: String,
    pub item: String,
    pub error: String,
}

pub fn read_history(root: &Path) -> Result<HistoryData, DashboardError> {
    let (_, _, connection) = open_index(root)?;
    let unreadable = |_| DashboardError::IndexUnreadable;

    let mut statement = connection
        .prepare(
            "SELECT id, source, mode, status, started_at, finished_at, imported_count,
                    skipped_duplicates, failed_count, storage_added, warnings
             FROM backup_runs ORDER BY id DESC LIMIT ?1",
        )
        .map_err(unreadable)?;
    let runs = statement
        .query_map([RUN_LIMIT as i64], run_from)
        .map_err(unreadable)?
        .collect::<Result<_, _>>()
        .map_err(unreadable)?;

    let mut statement = connection
        .prepare("SELECT source, item_path, error FROM import_errors ORDER BY id DESC LIMIT ?1")
        .map_err(unreadable)?;
    let errors = statement
        .query_map([ERROR_LIMIT as i64], |row| {
            Ok(HistoryError {
                source: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                item: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                error: row.get(2)?,
            })
        })
        .map_err(unreadable)?
        .collect::<Result<_, _>>()
        .map_err(unreadable)?;

    Ok(HistoryData { runs, errors })
}

fn run_from(row: &Row<'_>) -> rusqlite::Result<HistoryRun> {
    Ok(HistoryRun {
        id: row.get(0)?,
        source: row.get(1)?,
        mode: row.get(2)?,
        status: row.get(3)?,
        started_at: row.get(4)?,
        finished_at: row.get(5)?,
        imported: row.get(6)?,
        duplicates: row.get(7)?,
        failed: row.get(8)?,
        storage_added: row.get(9)?,
        warnings: warnings_from(row.get(10)?),
    })
}

// The column holds a JSON list, which is also YAML. Anything else is shown as it was written.
fn warnings_from(recorded: Option<String>) -> Vec<String> {
    let Some(recorded) = recorded.filter(|text| !text.trim().is_empty()) else {
        return Vec::new();
    };
    match YamlLoader::load_from_str(&recorded)
        .ok()
        .and_then(|documents| documents.into_iter().next())
    {
        Some(Yaml::Array(items)) => items.into_iter().filter_map(Yaml::into_string).collect(),
        _ => vec![recorded],
    }
}
