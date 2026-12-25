//! Tells which version of a vault a read saw, so that whatever changed it afterwards is noticed.

use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
#[cfg(test)]
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// A digest of what changes on disk when the vault does.
pub(crate) type Version = u64;

// The longest wait between tries of a read that keeps failing.
const LONGEST_WAIT: Duration = Duration::from_secs(30);
// The database header, whose change counter moves on every commit outside WAL mode.
const DATABASE_HEADER: usize = 100;
// A WAL starts with its salts, renewed each time it starts over.
const WAL_HEADER: usize = 32;
// Pieces of the database read from end to end, for file systems that keep no change time.
const SAMPLES: u64 = 16;
const SAMPLE: u64 = 256;
// The first copy of the WAL index header in `-shm`, which counts every commit in WAL mode.
const INDEX_HEADER: usize = 48;

/// Looks at the index files without keeping any of them open, so the database can be replaced.
/// No SQLite connection is used: `data_version` only compares on one held open.
///
/// Closing a file here would drop this process's SQLite locks on it under POSIX rules; Windows,
/// where the app runs, ties locks to the handle that took them.
#[derive(Clone, Default)]
pub(crate) struct Watch {
    // Lets a test stand in for a slow disk.
    #[cfg(test)]
    gate: Arc<Mutex<()>>,
}

impl Watch {
    /// An index that is missing, or leads out of the vault, is a version of its own: what was read
    /// from it before is then read again, and the screen says it could not be. Only reads, so it
    /// works on a read-only vault; it is only ever called away from the screen's thread.
    pub(crate) fn version(&self, root: &Path) -> Version {
        #[cfg(test)]
        let _gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        let mut digest = DefaultHasher::new();
        if let Some(database) = index_inside(root) {
            look(&database, DATABASE_HEADER).hash(&mut digest);
            sample(&database).hash(&mut digest);
            // An absent WAL and an empty one hold the same: no commits. A reader can create
            // either, and the `-shm` beside it, so they only count once the WAL has something.
            let wal = look(&beside(&database, "-wal"), WAL_HEADER).filter(|wal| wal.len > 0);
            if wal.is_some() {
                wal.hash(&mut digest);
                // Its size and times also move when a reader only rebuilds it: just the header.
                look(&beside(&database, "-shm"), INDEX_HEADER)
                    .map(|shm| shm.header)
                    .hash(&mut digest);
            }
        }
        fs::metadata(root.join("logs/localvault_backup.lock"))
            .and_then(|lock| lock.modified())
            .ok()
            .hash(&mut digest);
        digest.finish()
    }

    #[cfg(test)]
    pub(crate) fn stall(&self, time: Duration) -> std::thread::JoinHandle<()> {
        let gate = self.gate.clone();
        let (held, holding) = std::sync::mpsc::channel();
        let stalled = std::thread::spawn(move || {
            let _guard = gate.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = held.send(());
            std::thread::sleep(time);
        });
        let _ = holding.recv();
        stalled
    }
}

// The database, when it is where its name says once every link is followed.
fn index_inside(root: &Path) -> Option<PathBuf> {
    let root = fs::canonicalize(root).ok()?;
    let database = fs::canonicalize(root.join("db/localvault.sqlite")).ok()?;
    database.starts_with(&root).then_some(database)
}

fn beside(database: &Path, suffix: &str) -> PathBuf {
    let mut name = database.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

// What tells one state of a plain file from another without reading all of it.
#[derive(Hash)]
struct Look {
    len: u64,
    modified: Option<SystemTime>,
    identity: Option<Identity>,
    header: Vec<u8>,
}

// The file is closed again before returning, as in `sample`.
fn look(path: &Path, header: usize) -> Option<Look> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    let identity = identity(&file);
    let mut bytes = Vec::with_capacity(header);
    file.take(header as u64).read_to_end(&mut bytes).ok()?;
    Some(Look {
        len: metadata.len(),
        modified: metadata.modified().ok(),
        identity,
        header: bytes,
    })
}

// Pieces spread evenly, the last one ending with the file.
fn sample(path: &Path) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let last = file.metadata().ok()?.len().saturating_sub(SAMPLE);
    let mut bytes = Vec::new();
    for piece in 0..SAMPLES {
        file.seek(SeekFrom::Start(last * piece / (SAMPLES - 1)))
            .ok()?;
        (&mut file).take(SAMPLE).read_to_end(&mut bytes).ok()?;
    }
    Some(bytes)
}

// Which file this is and when the file system last changed anything about it. Restoring or copying
// can give a file the old size and write time, but not the old identity and change time together:
// another file has another index, and writing over this one, or setting its times, moves the
// change time.
#[derive(Hash)]
struct Identity {
    volume: u64,
    index: u64,
    created: u64,
    changed: i64,
}

#[cfg(windows)]
fn identity(file: &File) -> Option<Identity> {
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, RawHandle};

    // `BY_HANDLE_FILE_INFORMATION` and `FILE_BASIC_INFO`; the standard library exposes neither
    // the file index nor the change time on stable Rust.
    #[repr(C)]
    #[derive(Default)]
    struct ByHandle {
        attributes: u32,
        created: [u32; 2],
        accessed: [u32; 2],
        written: [u32; 2],
        volume: u32,
        size: [u32; 2],
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct Basic {
        created: i64,
        accessed: i64,
        written: i64,
        changed: i64,
        attributes: u32,
    }
    const FILE_BASIC_INFO: i32 = 0;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: RawHandle, information: *mut ByHandle) -> i32;
        fn GetFileInformationByHandleEx(
            file: RawHandle,
            class: i32,
            information: *mut c_void,
            size: u32,
        ) -> i32;
    }

    let (mut by_handle, mut basic) = (ByHandle::default(), Basic::default());
    let handle = file.as_raw_handle();
    // SAFETY: the handle is open for as long as `file` is borrowed, and each pointer is to a
    // structure of the layout and size the call expects.
    let read = unsafe {
        GetFileInformationByHandle(handle, &mut by_handle) != 0
            && GetFileInformationByHandleEx(
                handle,
                FILE_BASIC_INFO,
                (&raw mut basic).cast(),
                size_of::<Basic>() as u32,
            ) != 0
    };
    read.then(|| Identity {
        volume: by_handle.volume.into(),
        index: u64::from(by_handle.index_high) << 32 | u64::from(by_handle.index_low),
        created: u64::from(by_handle.created[1]) << 32 | u64::from(by_handle.created[0]),
        changed: basic.changed,
    })
}

#[cfg(unix)]
fn identity(file: &File) -> Option<Identity> {
    use std::os::unix::fs::MetadataExt as _;

    let metadata = file.metadata().ok()?;
    Some(Identity {
        volume: metadata.dev(),
        index: metadata.ino(),
        created: 0,
        changed: metadata.ctime() * 1_000_000_000 + metadata.ctime_nsec(),
    })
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
            let _ = asked.set(Some(watch.version(&root)));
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
    use rusqlite::Connection;

    use super::*;

    #[test]
    fn a_failed_read_is_due_again_though_the_version_is_the_one_shown() {
        let before = Some(1);
        let during = Some(2);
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

    fn test_index(name: &str, journal: &str) -> (PathBuf, Connection) {
        let root = std::env::temp_dir().join(format!("lvault-watch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("db")).expect("create disposable test root");
        let writer =
            Connection::open(root.join("db/localvault.sqlite")).expect("create synthetic index");
        writer
            .execute_batch(&format!(
                "PRAGMA journal_mode={journal}; CREATE TABLE runs (id INTEGER);"
            ))
            .expect("create synthetic schema");
        (root, writer)
    }

    // As the app's own reads: a read-only connection, closed again.
    fn read(root: &Path) {
        let (_, _, connection) = crate::dashboard::open_index(root).expect("open the index");
        connection
            .query_row("SELECT COUNT(*) FROM runs", [], |row| row.get::<_, i64>(0))
            .expect("read the index");
    }

    fn assert_each_commit_is_seen(root: &Path, writer: &Connection, context: &str) {
        let watch = Watch::default();
        let mut stamp = Stamp::default();
        // Several in a row: the later ones may move neither the size nor the write time.
        for commit in 0..5 {
            stamp.before(&watch, root, read)();
            stamp.finish(true);
            read(root);
            assert!(
                !stamp.outdated(Some(watch.version(root))),
                "{context}: reading alone changed the version before commit {commit}"
            );
            writer
                .execute_batch("INSERT INTO runs VALUES (1);")
                .expect("commit");
            assert!(
                stamp.outdated(Some(watch.version(root))),
                "{context}: commit {commit} was not seen"
            );
        }
    }

    #[test]
    fn a_commit_by_another_connection_changes_the_version() {
        for journal in ["DELETE", "WAL"] {
            let (root, writer) = test_index(journal, journal);
            assert_each_commit_is_seen(&root, &writer, journal);
            drop(writer);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn a_commit_is_seen_after_the_wal_starts_over() {
        let (root, writer) = test_index("restart", "WAL");
        for id in 0..50 {
            writer
                .execute("INSERT INTO runs VALUES (?1)", [id])
                .expect("grow the WAL");
        }
        writer
            .query_row("PRAGMA wal_checkpoint(RESTART)", [], |_| Ok(()))
            .expect("start the WAL over");
        assert_each_commit_is_seen(&root, &writer, "restarted WAL");
        drop(writer);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_commit_by_a_writer_that_already_left_is_seen() {
        for journal in ["DELETE", "WAL"] {
            let (root, writer) = test_index(&format!("left-{journal}"), journal);
            drop(writer);
            let watch = Watch::default();
            let mut stamp = Stamp::default();
            stamp.before(&watch, &root, read)();
            stamp.finish(true);

            Connection::open(root.join("db/localvault.sqlite"))
                .expect("open the index again")
                .execute_batch("INSERT INTO runs VALUES (1);")
                .expect("commit");

            assert!(stamp.outdated(Some(watch.version(&root))), "{journal}");
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn a_swap_that_keeps_size_and_write_time_changes_the_version() {
        // Far from the header and from every sample, so only the file system can tell.
        const UNSAMPLED: usize = 5000;
        let (root, writer) = test_index("swap", "DELETE");
        writer
            .execute_batch(
                "CREATE TABLE bulk (data BLOB); INSERT INTO bulk VALUES (zeroblob(1000000));",
            )
            .expect("grow the index");
        drop(writer);
        let database = root.join("db/localvault.sqlite");
        let spare = root.join("db/spare.sqlite");
        let watch = Watch::default();
        let written = fs::metadata(&database)
            .and_then(|metadata| metadata.modified())
            .expect("write time");
        let keep_time = |path: &Path| {
            File::options()
                .write(true)
                .open(path)
                .and_then(|file| file.set_modified(written))
                .expect("set the old write time");
        };
        let changed = || {
            let mut bytes = fs::read(&database).expect("read the index");
            bytes[UNSAMPLED] ^= 1;
            bytes
        };

        for way in ["written over", "copied over", "moved over"] {
            let before = watch.version(&root);
            assert_eq!(watch.version(&root), before, "looking changed it");
            let len = fs::metadata(&database).expect("index").len();
            std::thread::sleep(Duration::from_millis(50));
            match way {
                "written over" => fs::write(&database, changed()).expect("write over"),
                "copied over" => {
                    fs::write(&spare, changed()).expect("prepare a copy");
                    keep_time(&spare);
                    fs::copy(&spare, &database).expect("copy over");
                }
                _ => {
                    fs::write(&spare, changed()).expect("prepare another file");
                    keep_time(&spare);
                    fs::rename(&spare, &database).expect("move over");
                }
            }
            keep_time(&database);

            let after = fs::metadata(&database).expect("index");
            assert_eq!((after.len(), after.modified().ok()), (len, Some(written)));
            assert_ne!(watch.version(&root), before, "{way}");
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn the_samples_reach_the_end_of_the_database() {
        let (root, writer) = test_index("sample", "DELETE");
        drop(writer);
        let database = root.join("db/localvault.sqlite");
        let before = sample(&database).expect("sample the index");
        let mut bytes = fs::read(&database).expect("read the index");
        *bytes.last_mut().expect("not empty") ^= 1;
        fs::write(&database, bytes).expect("change the last byte");

        assert_ne!(sample(&database).expect("sample again"), before);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn looking_keeps_no_file_open_so_the_database_can_be_replaced() {
        let (root, writer) = test_index("replace", "DELETE");
        drop(writer);
        let database = root.join("db/localvault.sqlite");
        let watch = Watch::default();
        let before = watch.version(&root);
        read(&root);
        let replacement = root.join("db/replacement.sqlite");
        Connection::open(&replacement)
            .expect("create the replacement")
            .execute_batch("CREATE TABLE runs (id INTEGER); CREATE TABLE more (id INTEGER);")
            .expect("fill the replacement");

        std::fs::rename(&replacement, &database).expect("replace the database");

        assert_ne!(watch.version(&root), before);
        let _ = std::fs::remove_dir_all(root);
    }
}
