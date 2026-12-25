//! Tells which version of a vault a read saw, so that whatever changed it afterwards is noticed.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use rusqlite::Connection;

use crate::dashboard::open_index;

/// The connection asked, the commits it has seen from others, and the backup lock.
pub(crate) type Version = (u64, i64, Option<SystemTime>);

static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(0);

/// Holds one read-only connection: SQLite's `data_version` only compares on the same one.
#[derive(Default)]
pub(crate) struct Watch {
    held: Option<(PathBuf, u64, Connection)>,
}

impl Watch {
    /// `None` while the index cannot be asked, as when a commit holds it.
    pub(crate) fn version(&mut self, root: &Path) -> Option<Version> {
        if self.held.as_ref().is_none_or(|(held, ..)| held != root) {
            let (_, _, connection) = open_index(root).ok()?;
            // This runs on the screen's thread, so it never waits for a writer.
            connection.busy_timeout(Duration::ZERO).ok()?;
            let id = NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed);
            self.held = Some((root.to_owned(), id, connection));
        }
        let (_, id, connection) = self.held.as_ref()?;
        let commits = connection
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .ok()?;
        let lock = std::fs::metadata(root.join("logs/localvault_backup.lock"))
            .and_then(|lock| lock.modified())
            .ok();
        Some((*id, commits, lock))
    }
}

/// What a screen shows, or has asked for, by the version it was read at.
#[derive(Clone, Copy, Default)]
pub(crate) struct Stamp {
    asked: Option<Version>,
    shown: Option<Version>,
}

impl Stamp {
    /// Called before a read starts, so a change made while it runs is still seen.
    pub(crate) fn ask(&mut self, version: Option<Version>) {
        self.asked = version;
    }

    /// Called only when a read succeeded: a failed one stays outdated and is tried again.
    pub(crate) fn publish(&mut self) {
        self.shown = self.asked;
    }

    pub(crate) fn outdated(&self, current: Option<Version>) -> bool {
        self.shown.is_none() || (current.is_some() && self.shown != current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_by_another_connection_outdates_what_was_read_before_it() {
        for journal in ["DELETE", "WAL"] {
            let root =
                std::env::temp_dir().join(format!("lvault-watch-{journal}-{}", std::process::id()));
            std::fs::create_dir_all(root.join("db")).expect("create disposable test root");
            let writer = Connection::open(root.join("db/localvault.sqlite"))
                .expect("create synthetic index");
            writer
                .execute_batch(&format!(
                    "PRAGMA journal_mode={journal}; CREATE TABLE runs (id INTEGER);"
                ))
                .expect("create synthetic schema");
            let mut watch = Watch::default();
            let mut stamp = Stamp::default();
            stamp.ask(watch.version(&root));
            stamp.publish();
            assert!(!stamp.outdated(watch.version(&root)), "{journal}");

            writer
                .execute_batch("INSERT INTO runs VALUES (1);")
                .expect("commit");
            assert!(stamp.outdated(watch.version(&root)), "{journal}");

            drop((writer, watch));
            let _ = std::fs::remove_dir_all(root);
        }
    }
}
