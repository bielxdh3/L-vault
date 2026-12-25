//! Read-only port of the index and filesystem checks in `health.py` and `recovery_freshness.py`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension as _};
use yaml_rust2::Yaml;

use crate::dashboard::{DashboardError, ManagedRoots, open_index, read_file_sizes};
use crate::protection::{Drill, Protection, Replica, Scheduler, read_protection, windows_tasks};
use crate::runner::is_fresh;
use crate::yaml;

const FRESHNESS_DAYS: f64 = 30.0;
const DEFAULT_MINIMUM_FREE_GB: f64 = 20.0;
const LOCK_STALE_AFTER: Duration = Duration::from_secs(12 * 60 * 60);
const GIB: f64 = 1_073_741_824.0;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Evidence {
    Current,
    Stale,
    #[default]
    Missing,
    Failed,
    Unknown,
}

impl Evidence {
    fn describe(self) -> &'static str {
        match self {
            Self::Current => "Evidência dos últimos 30 dias",
            Self::Stale => "A última evidência tem mais de 30 dias",
            Self::Missing => "Nenhuma evidência registrada",
            Self::Failed => {
                "A última execução teve alerta, falhou, foi interrompida ou tem data no futuro"
            }
            Self::Unknown => "A última execução não permite confirmar o resultado",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LockState {
    #[default]
    Clear,
    Active,
    Stale,
    /// The lock could not be looked up, so it is not known to be absent.
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Run {
    pub label: &'static str,
    pub source: String,
    pub mode: String,
    pub status: String,
    pub started_at: String,
}

/// Indexed files grouped by where they came from, as recorded in the index.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SourceTotal {
    pub source: String,
    pub files: u64,
    pub bytes: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HealthData {
    pub free_bytes: Option<u64>,
    pub minimum_free_gb: Option<f64>,
    pub indexed_files: u64,
    pub indexed_bytes: i128,
    pub missing_files: u64,
    /// Index paths that are outside the managed folders (never touched) or inaccessible.
    pub unchecked_files: u64,
    pub daily_backup: Evidence,
    pub full_verification: Evidence,
    pub lock: LockState,
    /// `None` when a storage folder could not be listed.
    pub temp_files: Option<u64>,
    pub duplicate_groups: u64,
    pub duplicate_bytes: i64,
    pub import_errors: u64,
    pub stale_runs: u64,
    pub runs: Vec<Run>,
    pub sources: Vec<SourceTotal>,
    pub protection: Protection,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

impl HealthData {
    pub fn checks(&self) -> Vec<Check> {
        let check = |name, ok, detail: String| Check { name, ok, detail };
        let (space_ok, space) = match (self.free_bytes, self.minimum_free_gb) {
            (Some(free), Some(minimum)) => (
                free as f64 >= minimum * GIB,
                format!(
                    "{:.1} GiB livres; mínimo configurado {minimum:.1} GiB",
                    free as f64 / GIB
                ),
            ),
            _ => (
                false,
                "Não foi possível ler o espaço ou o mínimo configurado".to_owned(),
            ),
        };
        let mut index = format!("{} arquivo(s) ausente(s)", self.missing_files);
        if self.unchecked_files > 0 {
            index.push_str(&format!(
                "; {} não verificado(s): fora do cofre ou inacessível(is)",
                self.unchecked_files
            ));
        }
        let (task_ok, task) = match &self.protection.scheduler {
            Scheduler::Registered(name) => (true, format!("“{name}” registrada no Windows")),
            Scheduler::Disabled(name) => (false, format!("“{name}” está desativada no Windows")),
            Scheduler::NotRegistered(name) => {
                (false, format!("“{name}” não está registrada no Windows"))
            }
            Scheduler::Failed => (
                false,
                "Não foi possível ler as tarefas do Windows".to_owned(),
            ),
            Scheduler::NotChecked => (
                false,
                "Não verificada: configuração ilegível ou prefixo fora do padrão".to_owned(),
            ),
        };
        let mut checks = vec![
            check("Espaço livre", space_ok, space),
            check(
                "Índice do cofre",
                self.missing_files == 0 && self.unchecked_files == 0,
                index,
            ),
            check(
                "Último backup",
                self.daily_backup == Evidence::Current,
                self.daily_backup.describe().to_owned(),
            ),
            check(
                "Verificação completa",
                self.full_verification == Evidence::Current,
                self.full_verification.describe().to_owned(),
            ),
            check(
                "Arquivos temporários",
                self.temp_files == Some(0),
                match self.temp_files {
                    Some(0) => "Nenhum temporário conhecido".to_owned(),
                    Some(count) => format!("{count} temporário(s) conhecido(s)"),
                    None => "Não foi possível verificar todas as pastas".to_owned(),
                },
            ),
            check(
                "Lock de backup",
                matches!(self.lock, LockState::Clear | LockState::Active),
                match self.lock {
                    LockState::Clear => "Nenhum lock de backup ativo",
                    LockState::Active => "Lock de backup ativo",
                    LockState::Stale => "Lock de backup antigo",
                    LockState::Unknown => "Não foi possível verificar o lock de backup",
                }
                .to_owned(),
            ),
            check(
                "Ensaio de restauração",
                self.protection.drill == Drill::Current,
                self.protection.drill.describe().to_owned(),
            ),
            check("Agendador do Windows", task_ok, task),
        ];
        // As the web page: a configured replica without a recent completed copy asks for attention.
        let replica = match &self.protection.replica {
            Replica::NotConfigured => None,
            Replica::Recorded { current: true, .. } => {
                Some((true, "Cópia concluída nos últimos 30 dias".to_owned()))
            }
            Replica::Recorded { situation, .. } => Some((
                false,
                format!("Registrada como {situation}; sem cópia concluída nos últimos 30 dias"),
            )),
            Replica::Unavailable(_) => Some((
                false,
                "Destino configurado, manifesto indisponível".to_owned(),
            )),
            Replica::NotChecked(_) => Some((
                false,
                "Destino configurado não pôde ser verificado".to_owned(),
            )),
            Replica::Unreadable => Some((
                false,
                "Não foi possível ler a configuração ou o manifesto".to_owned(),
            )),
        };
        checks.extend(replica.map(|(ok, detail)| check("Réplica de arquivos", ok, detail)));
        checks
    }
}

pub fn read_health(root: &Path) -> Result<HealthData, DashboardError> {
    read_health_with(root, windows_tasks)
}

// `tasks` returns the Windows task list; the screen keeps one answer instead of asking again.
pub(crate) fn read_health_with(
    root: &Path,
    tasks: impl FnOnce() -> Option<String>,
) -> Result<HealthData, DashboardError> {
    let (configured_root, root, connection) = open_index(root)?;
    let managed = ManagedRoots::new(&configured_root, &root, &["vault", "inbox/google_takeout"]);

    let snapshot = connection.unchecked_transaction().map_err(unreadable)?;
    let file_sizes = read_file_sizes(&snapshot)?;
    let daily_backup = daily_backup(&snapshot).map_err(unreadable)?;
    let full_verification = full_verification(&snapshot).map_err(unreadable)?;
    let runs = read_runs(&snapshot).map_err(unreadable)?;
    let sources = read_sources(&snapshot).map_err(unreadable)?;
    let mut health = HealthData {
        daily_backup,
        full_verification,
        runs,
        sources,
        duplicate_groups: count(&snapshot, "SELECT COUNT(*) FROM duplicate_groups")?,
        duplicate_bytes: snapshot
            .query_row(
                "SELECT COALESCE(SUM(g.total_size - COALESCE((SELECT MAX(f.size)
                     FROM duplicate_files d JOIN files f ON f.id = d.file_id
                     WHERE d.group_id = g.id), 0)), 0)
                 FROM duplicate_groups g",
                [],
                |row| row.get(0),
            )
            .map_err(unreadable)?,
        import_errors: count(
            &snapshot,
            "SELECT COUNT(*) FROM import_errors WHERE created_at >= datetime('now', '-7 days')",
        )?,
        stale_runs: count(
            &snapshot,
            "SELECT COUNT(*) FROM backup_runs WHERE status = 'interrupted'
                 OR (status = 'running' AND (julianday(started_at) IS NULL
                     OR julianday(started_at) <= julianday('now', '-12 hours')))",
        )?,
        ..HealthData::default()
    };
    health.lock = lock_state(&root);
    // What follows can take long, so the index is closed and free to be replaced.
    drop(snapshot);
    drop(connection);
    let clock = Connection::open_in_memory().map_err(unreadable)?;
    health.protection = read_protection(&root, &clock, tasks);

    for (path, size) in file_sizes {
        health.indexed_files += 1;
        health.indexed_bytes = health
            .indexed_bytes
            .saturating_add(i128::from(size.unwrap_or(0)));
        match managed.allowed_path(path.as_deref()) {
            Some(path) => match path.try_exists() {
                Ok(true) => {}
                Ok(false) => health.missing_files += 1,
                Err(_) => health.unchecked_files += 1,
            },
            None => health.unchecked_files += 1,
        }
    }
    health.temp_files = temp_files(&root);
    health.minimum_free_gb = minimum_free_gb(&root);
    health.free_bytes = free_bytes(&root);
    Ok(health)
}

fn unreadable(_: rusqlite::Error) -> DashboardError {
    DashboardError::IndexUnreadable
}

fn count(connection: &Connection, query: &str) -> Result<u64, DashboardError> {
    connection
        .query_row(query, [], |row| row.get::<_, i64>(0))
        .map(|value| value.max(0) as u64)
        .map_err(unreadable)
}

// Age in days of a finished run; only timestamps that name their time zone are trusted.
const AGE_SQL: &str = "CASE WHEN finished_at LIKE '%Z' OR finished_at LIKE '%+__:__'
         OR finished_at LIKE '%-__:__'
     THEN julianday('now') - julianday(finished_at) END";

fn freshness(status: &str, age_days: Option<f64>) -> Evidence {
    match (status, age_days) {
        ("warning" | "failed" | "interrupted", _) => Evidence::Failed,
        ("ok", Some(age)) if age < 0.0 => Evidence::Failed,
        ("ok", Some(age)) if age > FRESHNESS_DAYS => Evidence::Stale,
        ("ok", Some(_)) => Evidence::Current,
        _ => Evidence::Unknown,
    }
}

fn latest_run(
    connection: &Connection,
    source: &str,
    mode: &str,
) -> rusqlite::Result<Option<(i64, String, Option<f64>)>> {
    connection
        .query_row(
            &format!(
                "SELECT id, status, {AGE_SQL} FROM backup_runs
                 WHERE source = ?1 AND mode = ?2 ORDER BY id DESC LIMIT 1"
            ),
            [source, mode],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
}

fn daily_backup(connection: &Connection) -> rusqlite::Result<Evidence> {
    let Some((id, status, age)) = latest_run(connection, "localvault", "daily_backup")? else {
        return Ok(Evidence::Missing);
    };
    if status != "ok" {
        return Ok(freshness(&status, age));
    }
    // A successful run only counts when its capture manifest was sealed.
    let has_table = connection
        .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'backup_manifests'")?
        .exists([])?;
    let sealed = has_table
        && connection
            .prepare("SELECT 1 FROM backup_manifests WHERE run_id = ?1")?
            .exists([id])?;
    Ok(if sealed {
        freshness(&status, age)
    } else {
        Evidence::Missing
    })
}

fn full_verification(connection: &Connection) -> rusqlite::Result<Evidence> {
    Ok(latest_run(connection, "vault", "verify_full")?
        .map_or(Evidence::Missing, |(_, status, age)| {
            freshness(&status, age)
        }))
}

fn read_runs(connection: &Connection) -> rusqlite::Result<Vec<Run>> {
    let mut runs = Vec::new();
    for (label, filter) in [
        ("Última execução", "1"),
        ("Último sucesso", "status = 'ok'"),
        ("Último resultado parcial", "status = 'warning'"),
        ("Última falha", "status = 'failed'"),
        (
            "Última verificação completa concluída",
            "source = 'vault' AND mode = 'verify_full' AND status = 'ok'",
        ),
    ] {
        let run = connection
            .query_row(
                &format!(
                    "SELECT source, mode, status, started_at FROM backup_runs
                     WHERE {filter} ORDER BY id DESC LIMIT 1"
                ),
                [],
                |row| {
                    Ok(Run {
                        label,
                        source: row.get(0)?,
                        mode: row.get(1)?,
                        status: row.get(2)?,
                        started_at: row.get(3)?,
                    })
                },
            )
            .optional()?;
        runs.extend(run);
    }
    Ok(runs)
}

fn read_sources(connection: &Connection) -> rusqlite::Result<Vec<SourceTotal>> {
    let mut statement = connection.prepare(
        "SELECT COALESCE(source, 'unknown') AS origin, COUNT(*), COALESCE(SUM(size), 0)
         FROM files GROUP BY origin ORDER BY origin",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(SourceTotal {
            source: row.get(0)?,
            files: row.get::<_, i64>(1)?.max(0) as u64,
            bytes: row.get(2)?,
        })
    })?;
    rows.collect()
}

// A storage folder of the vault; links that leave the vault are not followed.
fn contained(root: &Path, relative: &str) -> Option<PathBuf> {
    let path = std::fs::canonicalize(root.join(relative)).ok()?;
    path.starts_with(root).then_some(path)
}

// `Some(None)` only when the entry is known to be absent; `None` when the lookup itself failed.
fn lookup<T>(result: std::io::Result<T>) -> Option<Option<T>> {
    match result {
        Ok(found) => Some(Some(found)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

fn lock_state(root: &Path) -> LockState {
    let path = root.join("logs/localvault_backup.lock");
    let metadata = match lookup(std::fs::symlink_metadata(&path)) {
        Some(Some(metadata)) => metadata,
        Some(None) => return LockState::Clear,
        None => return LockState::Unknown,
    };

    // Aged exactly as the Backups screen and the command line age it. A link out of the vault is
    // not read, so only its own time counts.
    let fresh = match contained(root, "logs/localvault_backup.lock") {
        Some(path) => is_fresh(&path),
        None => metadata.modified().is_ok_and(|modified| {
            modified
                .elapsed()
                .map_or(true, |age| age <= LOCK_STALE_AFTER)
        }),
    };
    if fresh {
        LockState::Active
    } else {
        LockState::Stale
    }
}

fn temp_files(root: &Path) -> Option<u64> {
    let mut total = 0;
    for folder in ["", "config", "db", "logs", "reports", "inbox", "vault"] {
        if lookup(std::fs::metadata(root.join(folder)))?.is_none() {
            continue;
        }
        for entry in std::fs::read_dir(contained(root, folder)?).ok()? {
            let name = entry.ok()?.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(".localvault_tmp_") && name.ends_with(".part") {
                total += 1;
            }
        }
    }
    Some(total)
}

// Reads `safety.minimum_free_gb` from any YAML spelling the product accepts. What cannot be
// understood is reported as unreadable instead of silently applying the default.
fn minimum_free_gb(root: &Path) -> Option<f64> {
    let default = Some(DEFAULT_MINIMUM_FREE_GB);
    if lookup(std::fs::metadata(root.join("config/config.yaml")))?.is_none() {
        return default;
    }
    let text = std::fs::read_to_string(contained(root, "config/config.yaml")?).ok()?;
    let documents = yaml::load(text.trim_start_matches('\u{feff}'))?;
    let config = match documents.as_slice() {
        [] | [Yaml::Null] => return default,
        [config @ Yaml::Hash(_)] => config,
        _ => return None,
    };
    let safety = match &config["safety"] {
        Yaml::BadValue if config["<<"].is_badvalue() => return default,
        safety @ Yaml::Hash(_) => safety,
        _ => return None,
    };
    match &safety["minimum_free_gb"] {
        Yaml::BadValue if safety["<<"].is_badvalue() => default,
        Yaml::Integer(value) => Some(*value as f64),
        Yaml::Real(value) | Yaml::String(value) => {
            value.parse().ok().filter(|gb: &f64| gb.is_finite())
        }
        _ => None,
    }
}

#[cfg(windows)]
fn free_bytes(root: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt as _;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_to_caller: *mut u64,
            total: *mut u64,
            total_free: *mut u64,
        ) -> i32;
    }

    let path: Vec<u16> = root.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0_u64;
    // SAFETY: `path` is NUL-terminated and `free` outlives the call; the other outputs are optional.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

#[cfg(not(windows))]
fn free_bytes(_root: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use std::io::{Error, ErrorKind};

    use super::{Evidence, freshness, lookup};

    #[test]
    fn only_not_found_counts_as_absent() {
        let absent = lookup::<()>(Err(Error::from(ErrorKind::NotFound)));
        let denied = lookup::<()>(Err(Error::from(ErrorKind::PermissionDenied)));

        assert_eq!(absent, Some(None));
        assert_eq!(denied, None);
        assert_eq!(lookup(Ok(1)), Some(Some(1)));
    }

    #[test]
    fn failed_evidence_names_every_outcome_it_covers() {
        for status in ["warning", "failed", "interrupted"] {
            assert_eq!(freshness(status, None), Evidence::Failed);
        }
        assert_eq!(freshness("ok", Some(-1.0)), Evidence::Failed);
        assert_eq!(
            Evidence::Failed.describe(),
            "A última execução teve alerta, falhou, foi interrompida ou tem data no futuro"
        );
    }

    #[test]
    fn a_configured_replica_without_a_recent_copy_asks_for_attention() {
        use super::{HealthData, Protection, Replica};

        let check = |replica| {
            HealthData {
                protection: Protection {
                    replica,
                    ..Protection::default()
                },
                ..HealthData::default()
            }
            .checks()
            .into_iter()
            .find(|check| check.name == "Réplica de arquivos")
            .map(|check| check.ok)
        };
        let recorded = |current| Replica::Recorded {
            destination: "copy".to_owned(),
            situation: "Concluída",
            date: None,
            current,
        };

        assert_eq!(check(Replica::NotConfigured), None);
        assert_eq!(check(recorded(true)), Some(true));
        for failing in [
            recorded(false),
            Replica::Unavailable("copy".to_owned()),
            Replica::NotChecked("copy".to_owned()),
            Replica::Unreadable,
        ] {
            assert_eq!(check(failing.clone()), Some(false), "{failing:?}");
        }
    }

    // SQLite's handle does not share deletion on Windows, so a rename tells whether it is open.
    #[cfg(windows)]
    #[test]
    fn the_index_is_closed_before_the_task_list_is_asked_for() {
        let root = std::env::temp_dir().join(format!("lvault-closed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("db")).expect("create disposable test root");
        let database = root.join("db/localvault.sqlite");
        rusqlite::Connection::open(&database)
            .expect("create synthetic index")
            .execute_batch(
                "CREATE TABLE files (id INTEGER PRIMARY KEY, path TEXT, size INTEGER, source TEXT);
                 CREATE TABLE backup_runs (
                     id INTEGER PRIMARY KEY, source TEXT, mode TEXT, status TEXT,
                     started_at TEXT, finished_at TEXT
                 );
                 CREATE TABLE import_errors (id INTEGER PRIMARY KEY, created_at TEXT);
                 CREATE TABLE duplicate_groups (id INTEGER PRIMARY KEY, total_size INTEGER);
                 CREATE TABLE duplicate_files (group_id INTEGER, file_id INTEGER);",
            )
            .expect("create synthetic schema");

        let mut replaceable = None;
        let health = super::read_health_with(&root, || {
            let aside = root.join("db/aside.sqlite");
            replaceable = Some(
                std::fs::rename(&database, &aside)
                    .and_then(|()| std::fs::rename(&aside, &database))
                    .is_ok(),
            );
            Some(String::new())
        });
        let _ = std::fs::remove_dir_all(&root);

        assert!(health.is_ok());
        assert_eq!(replaceable, Some(true));
    }
}
