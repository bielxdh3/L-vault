//! Tells which version of a vault a read saw, so that whatever changed it afterwards is noticed.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

use rusqlite::Connection;

use crate::dashboard::open_index;

/// The connection asked, the commits it has seen from others, and the backup lock.
pub(crate) type Version = (u64, i64, Option<SystemTime>);

static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(0);

/// Holds one read-only connection: SQLite's `data_version` only compares on the same one. It is
/// shared by the background reads and only ever asked from them, never from the screen's thread.
#[derive(Clone, Default)]
pub(crate) struct Watch(Arc<Mutex<Held>>);

#[derive(Default)]
struct Held(Option<(PathBuf, u64, Connection)>);

impl Watch {
    /// `None` while the index cannot be asked, as when a commit holds it.
    pub(crate) fn version(&self, root: &Path) -> Option<Version> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .version(root)
    }

    // Lets a test stand in for a slow disk.
    #[cfg(test)]
    pub(crate) fn stall(&self, time: Duration) -> std::thread::JoinHandle<()> {
        let watch = self.0.clone();
        let (held, holding) = std::sync::mpsc::channel();
        let stalled = std::thread::spawn(move || {
            let _guard = watch.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = held.send(());
            std::thread::sleep(time);
        });
        let _ = holding.recv();
        stalled
    }
}

impl Held {
    fn version(&mut self, root: &Path) -> Option<Version> {
        if self.0.as_ref().is_none_or(|(held, ..)| held != root) {
            let (_, _, connection) = open_index(root).ok()?;
            // A writer is not waited for: the next look asks again.
            connection.busy_timeout(Duration::ZERO).ok()?;
            let id = NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed);
            self.0 = Some((root.to_owned(), id, connection));
        }
        let (_, id, connection) = self.0.as_ref()?;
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
#[derive(Default)]
pub(crate) struct Stamp {
    asked: Arc<OnceLock<Option<Version>>>,
    shown: Option<Version>,
}

impl Stamp {
    /// The read to run in the background. It notes the version before reading, so a change made
    /// while it runs is still seen.
    pub(crate) fn before<T: 'static>(
        &mut self,
        watch: &Watch,
        root: &Path,
        read: impl FnOnce(&Path) -> T + Send + 'static,
    ) -> Box<dyn FnOnce() -> T + Send> {
        let asked = Arc::new(OnceLock::new());
        self.asked = asked.clone();
        let (watch, root) = (watch.clone(), root.to_owned());
        Box::new(move || {
            let _ = asked.set(watch.version(&root));
            read(&root)
        })
    }

    /// Called only when a read succeeded: a failed one stays outdated and is tried again.
    pub(crate) fn publish(&mut self) {
        self.shown = self.asked.get().copied().flatten();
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
            let watch = Watch::default();
            let mut stamp = Stamp::default();
            stamp.before(&watch, &root, |_| ())();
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
