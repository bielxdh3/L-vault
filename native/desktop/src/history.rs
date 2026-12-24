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
    read_history_with(root, || {})
}

fn read_history_with(
    root: &Path,
    between_queries: impl FnOnce(),
) -> Result<HistoryData, DashboardError> {
    let (_, _, connection) = open_index(root)?;
    let unreadable = |_| DashboardError::IndexUnreadable;

    // One read transaction: a run is finished and its errors recorded in one commit, so the two
    // queries must see the same snapshot.
    let snapshot = connection.unchecked_transaction().map_err(unreadable)?;
    let mut statement = snapshot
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
    between_queries();

    let mut statement = snapshot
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

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::*;

    #[test]
    fn a_run_finishing_during_the_read_does_not_mix_snapshots() {
        let root =
            std::env::temp_dir().join(format!("lvault-history-snapshot-{}", std::process::id()));
        std::fs::create_dir_all(root.join("db")).expect("create disposable test root");
        let writer =
            Connection::open(root.join("db/localvault.sqlite")).expect("create synthetic index");
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE backup_runs (
                     id INTEGER PRIMARY KEY, source TEXT, mode TEXT, status TEXT,
                     started_at TEXT, finished_at TEXT, imported_count INTEGER,
                     skipped_duplicates INTEGER, failed_count INTEGER, storage_added INTEGER,
                     warnings TEXT
                 );
                 CREATE TABLE import_errors (
                     id INTEGER PRIMARY KEY, source TEXT, item_path TEXT, error TEXT
                 );
                 INSERT INTO backup_runs VALUES
                     (1, 'gmail', 'api', 'running', '2026-01-02', NULL, 0, 0, 0, 0, NULL);",
            )
            .expect("create synthetic schema");

        // As `finish_run` does: the run's result and its errors are committed together.
        let during = read_history_with(&root, || {
            writer
                .execute_batch(
                    "BEGIN;
                     UPDATE backup_runs SET status = 'warning', failed_count = 1 WHERE id = 1;
                     INSERT INTO import_errors VALUES (1, 'gmail', 'a.eml', 'falha');
                     COMMIT;",
                )
                .expect("finish the run");
        });
        let after = read_history(&root);
        drop(writer);
        let _ = std::fs::remove_dir_all(&root);

        let during = during.expect("read while the run finishes");
        assert_eq!(during.runs[0].status, "running");
        assert!(during.errors.is_empty());
        let after = after.expect("read after the run finished");
        assert_eq!(after.runs[0].status, "warning");
        assert_eq!(after.errors.len(), 1);
    }
}
