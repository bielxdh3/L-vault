//! Tells which version of a vault a read saw, so that whatever changed it afterwards is noticed.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use rusqlite::Connection;

use crate::dashboard::open_index;

/// The connection asked, the commits it has seen from others, and the backup lock.
pub(crate) type Version = (u64, i64, Option<SystemTime>);

// The longest wait between tries of a read that keeps failing.
const LONGEST_WAIT: Duration = Duration::from_secs(30);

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
    // How many reads in a row failed, and when the next try is due.
    failures: u32,
    retry_at: Option<Instant>,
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

    /// Every read ends here. A failed one stays outdated until one succeeds, even if the vault is
    /// back at the version already shown: at once the first time, then after 2, 4, 8 s and so on.
    pub(crate) fn finish(&mut self, succeeded: bool) {
        if succeeded {
            self.shown = self.asked.get().copied().flatten();
            self.failures = 0;
            self.retry_at = None;
        } else {
            self.failures = self.failures.saturating_add(1);
            let wait = match self.failures {
                1 => Duration::ZERO,
                more => Duration::from_secs(1 << (more - 1).min(5)).min(LONGEST_WAIT),
            };
            self.retry_at = Some(Instant::now() + wait);
        }
    }

    pub(crate) fn outdated(&self, current: Option<Version>) -> bool {
        self.outdated_at(current, Instant::now())
    }

    fn outdated_at(&self, current: Option<Version>, now: Instant) -> bool {
        let changed = |from: Option<Version>| current.is_some() && from != current;
        match self.retry_at {
            // A change since the failed try is worth another one without waiting.
            Some(due) => now >= due || changed(self.asked.get().copied().flatten()),
            None => self.shown.is_none() || changed(self.shown),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_read_is_due_again_though_the_version_is_the_one_shown() {
        let before = Some((0, 1, None));
        let during = Some((0, 2, None));
        let mut stamp = Stamp::default();
        let read = |stamp: &mut Stamp, version, succeeded| {
            stamp.asked = Arc::new(OnceLock::from(version));
            stamp.finish(succeeded);
        };
        read(&mut stamp, before, true);
        assert!(!stamp.outdated(before));

        // A change that is undone: the read made meanwhile failed.
        read(&mut stamp, during, false);
        assert!(stamp.outdated(before));

        // Failing again, the tries move apart, up to the longest wait.
        for (failures, wait) in [(2, 2), (3, 4), (4, 8), (5, 16), (6, 30), (7, 30)] {
            read(&mut stamp, before, false);
            let now = Instant::now();
            assert!(!stamp.outdated_at(before, now), "failure {failures}");
            assert!(
                stamp.outdated_at(before, now + Duration::from_secs(wait)),
                "failure {failures}"
            );
            assert!(
                stamp.outdated_at(during, now),
                "a new change is not waited on"
            );
        }

        read(&mut stamp, before, true);
        assert!(!stamp.outdated(before));
    }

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
            stamp.finish(true);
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
