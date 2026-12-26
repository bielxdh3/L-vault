//! Read-only evidence about the protections around the vault: restore drill, file replica and
//! Windows scheduled backup.
//!
//! The vault may come from someone else: its files are only read, never through a link, nothing
//! read from it is run or passed to a program, and replica content is never claimed as verified.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use yaml_rust2::Yaml;

use crate::settings::{FolderState, VaultFile, display, source_state, text_or, value, vault_text};
use crate::yaml;

const DRILL_DAYS: f64 = 90.0;
const POINTER: &str = ".localvault_replica_manifest.json";
/// The pointer lists up to 10,000 files.
const POINTER_LIMIT: u64 = 16 * 1_048_576;
// As long as the web page is willing to count a replica as current.
const REPLICA_DAYS: f64 = 30.0;
// A task list that takes longer is a failed lookup.
#[cfg(windows)]
const TASK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Drill {
    Current,
    Stale,
    #[default]
    Missing,
    Failed,
    /// The newest record is a drill on synthetic data, or did not finish.
    Inconclusive,
    /// The newest record could not be read or understood.
    Unreadable,
}

impl Drill {
    pub fn describe(self) -> &'static str {
        match self {
            Self::Current => "Ensaio com o cofre aprovado nos últimos 90 dias",
            Self::Stale => "O último ensaio aprovado tem mais de 90 dias",
            Self::Missing => "Nenhum ensaio registrado",
            Self::Failed => "O último ensaio falhou ou tem data no futuro",
            Self::Inconclusive => {
                "O último ensaio não comprova o cofre: usou dados sintéticos ou não terminou"
            }
            Self::Unreadable => "O registro do último ensaio não pôde ser lido",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Replica {
    #[default]
    NotConfigured,
    /// A network path, a link on the way or a failed lookup: nothing was followed.
    NotChecked(String),
    Unavailable(String),
    /// What the replica's own manifest says; its files are not checked here.
    Recorded {
        destination: String,
        situation: &'static str,
        /// `YYYY-MM-DD`, only when the manifest has a readable date and time zone.
        date: Option<String>,
        /// A completed copy, dated within the last 30 days.
        current: bool,
    },
    /// The vault configuration or the manifest could not be read.
    Unreadable,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Scheduler {
    Registered(String),
    Disabled(String),
    NotRegistered(String),
    /// The task list could not be read this time.
    Failed,
    #[default]
    NotChecked,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Protection {
    pub drill: Drill,
    pub replica: Replica,
    pub scheduler: Scheduler,
}

impl Protection {
    /// Something that may only have been busy, worth reading again.
    pub fn partial(&self) -> bool {
        self.drill == Drill::Unreadable
            || self.replica == Replica::Unreadable
            || self.scheduler == Scheduler::Failed
    }
}

/// `root` must be canonical. `tasks` returns the Windows task list as `schtasks /fo CSV /nh`.
pub(crate) fn read_protection(
    root: &Path,
    index: &Connection,
    tasks: impl FnOnce() -> Option<String>,
) -> Protection {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    let config = read_config(root);
    Protection {
        drill: read_drill(root, index),
        replica: config.as_ref().map_or(Replica::Unreadable, |config| {
            read_replica(root, config, home.as_deref(), index)
        }),
        scheduler: config
            .as_ref()
            .and_then(task_name)
            .map_or(Scheduler::NotChecked, |name| {
                tasks().map_or(Scheduler::Failed, |list| find_task(&list, name))
            }),
    }
}

// `None` when `config.yaml` exists and cannot be understood. No file is an empty configuration.
fn read_config(root: &Path) -> Option<Yaml> {
    let text = match vault_text(root, &["config", "config.yaml"]) {
        VaultFile::Text(text) => text,
        VaultFile::Absent => String::new(),
        VaultFile::Refused => return None,
    };
    match yaml::load_config(text.trim_start_matches('\u{feff}'))? {
        Yaml::Null => Some(Yaml::Hash(Default::default())),
        config @ Yaml::Hash(_) => Some(config),
        _ => None,
    }
}

// Both records are JSON objects written by the product.
fn json(text: &str) -> Option<Yaml> {
    yaml::load_json(text).filter(|record| record.as_hash().is_some())
}

// Days since a timestamp that names its time zone; negative when it is in the future.
fn age_days(index: &Connection, timestamp: &str) -> Option<f64> {
    let zoned = timestamp.ends_with('Z')
        || timestamp
            .len()
            .checked_sub(6)
            .and_then(|start| timestamp.get(start..))
            .is_some_and(|zone| zone.starts_with(['+', '-']) && zone.as_bytes()[3] == b':');
    if !zoned {
        return None;
    }
    index
        .query_row(
            "SELECT julianday('now') - julianday(?1)",
            [timestamp],
            |row| row.get::<_, Option<f64>>(0),
        )
        .ok()
        .flatten()
}

fn read_drill(root: &Path, index: &Connection) -> Drill {
    let mut folder = root.to_owned();
    for part in ["reports", "restore-drills"] {
        folder.push(part);
        match fs::symlink_metadata(&folder) {
            Ok(found) if found.is_dir() => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Drill::Missing,
            _ => return Drill::Unreadable,
        }
    }
    let Ok(entries) = fs::read_dir(&folder) else {
        return Drill::Unreadable;
    };
    // The newest record by modification time, as the command line chooses it.
    let mut newest = None;
    for entry in entries {
        let Ok(entry) = entry else {
            return Drill::Unreadable;
        };
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !(name.starts_with("restore-drill-") && name.ends_with(".json")) {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|found| found.modified()) else {
            return Drill::Unreadable;
        };
        if newest.as_ref().is_none_or(|(best, _)| modified > *best) {
            newest = Some((modified, name));
        }
    }
    let Some((_, name)) = newest else {
        return Drill::Missing;
    };
    let VaultFile::Text(text) = vault_text(root, &["reports", "restore-drills", &name]) else {
        return Drill::Unreadable;
    };
    json(&text).map_or(Drill::Unreadable, |record| judge_drill(&record, index))
}

fn judge_drill(record: &Yaml, index: &Connection) -> Drill {
    let fixture = &record["fixture"];
    let evidence = &record["evidence"];
    let Some(synthetic) = fixture["synthetic"].as_bool() else {
        return Drill::Unreadable;
    };
    let well_formed = record["schema"].as_i64() == Some(1)
        && fixture["real_backup"].as_bool() == Some(!synthetic)
        && fixture["temporary"].as_bool() == Some(true)
        && fixture["bounded"].as_bool() == Some(true)
        && evidence["synthetic"].as_bool() == Some(synthetic)
        && evidence["persisted"].as_bool() == Some(true)
        && evidence["run_id"].as_str().is_some()
        && matches!(
            record["status"].as_str(),
            Some("passed" | "failed" | "running" | "unknown")
        )
        && valid_backup_link(&evidence["backup_manifest"]);
    if !well_formed {
        return Drill::Unreadable;
    }
    match record["status"].as_str() {
        Some("running" | "unknown") => Drill::Inconclusive,
        Some("passed" | "failed") if synthetic => Drill::Inconclusive,
        Some("failed") => Drill::Failed,
        Some("passed") => match record["finished_at_utc"]
            .as_str()
            .and_then(|finished| age_days(index, finished))
        {
            Some(age) if age < 0.0 => Drill::Failed,
            Some(age) if age > DRILL_DAYS => Drill::Stale,
            Some(_) => Drill::Current,
            None => Drill::Inconclusive,
        },
        _ => Drill::Unreadable,
    }
}

// As `_valid_restore_drill_record`: each link status has exactly its own fields.
fn valid_backup_link(link: &Yaml) -> bool {
    if link.is_badvalue() {
        return true;
    }
    let Some(fields) = link.as_hash() else {
        return false;
    };
    let positive = |key: &str| link[key].as_i64().is_some_and(|number| number >= 1);
    match link["status"].as_str() {
        Some("unlinked") => fields.len() == 1,
        Some("not_run" | "failed") => fields.len() == 2 && positive("run_id"),
        Some("verified") => {
            fields.len() == 4
                && positive("run_id")
                && positive("schema_version")
                && link["sha256"].as_str().is_some_and(|digest| {
                    digest.len() == 64
                        && digest
                            .bytes()
                            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                })
        }
        _ => false,
    }
}

fn read_replica(root: &Path, config: &Yaml, home: Option<&Path>, index: &Connection) -> Replica {
    let Some(section) = value(Some(config), "replica") else {
        return Replica::Unreadable;
    };
    let configured = match value(section, "destination") {
        None => return Replica::Unreadable,
        Some(None | Some(Yaml::Null | Yaml::Boolean(false) | Yaml::Integer(0))) => {
            return Replica::NotConfigured;
        }
        Some(Some(_)) => match text_or(section, "destination", "") {
            Some(text) if text.is_empty() => return Replica::NotConfigured,
            Some(text) => text,
            None => return Replica::Unreadable,
        },
    };
    let destination = match configured.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => match home {
            Some(home) => home.join(rest.trim_start_matches(['/', '\\'])),
            None => return Replica::NotChecked(configured),
        },
        // A relative destination is inside the vault folder, as the command line reads it.
        _ => root.join(&configured),
    };
    let shown = display(&destination);
    let Some(path) = destination.to_str() else {
        return Replica::NotChecked(shown);
    };
    match source_state(path, home) {
        FolderState::Found => {}
        FolderState::Missing => return Replica::Unavailable(shown),
        FolderState::NotChecked => return Replica::NotChecked(shown),
    }
    let pointer = destination.join(POINTER);
    match fs::symlink_metadata(&pointer) {
        Ok(found) if found.is_file() && found.len() <= POINTER_LIMIT => {}
        Ok(_) => return Replica::Unreadable,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Replica::Unavailable(shown);
        }
        Err(_) => return Replica::Unreadable,
    }
    let mut text = String::new();
    let read =
        fs::File::open(pointer).and_then(|file| file.take(POINTER_LIMIT).read_to_string(&mut text));
    let Some(manifest) = read.ok().and_then(|_| json(&text)) else {
        return Replica::Unreadable;
    };
    let situation = match manifest["status"].as_str() {
        Some("completed") => "Concluída",
        Some("dry_run") => "Prévia concluída",
        Some("incomplete") => "Incompleta",
        Some("rejected") => "Rejeitada",
        Some("low_space") => "Interrompida por falta de espaço",
        Some("stale") | None => "Desatualizada",
        Some(_) => "Situação não reconhecida",
    };
    let finished = if manifest["schema"].as_i64() == Some(2) {
        manifest["operation"]["completed_at"].as_str()
    } else {
        manifest["finished_at"]
            .as_str()
            .or_else(|| manifest["timestamp"].as_str())
    };
    let current = situation == "Concluída"
        && finished
            .and_then(|finished| age_days(index, finished))
            .is_some_and(|age| (0.0..=REPLICA_DAYS).contains(&age));
    let date = finished
        .filter(|finished| age_days(index, finished).is_some())
        .and_then(|finished| finished.get(..10))
        .map(str::to_owned);
    Replica::Recorded {
        destination: shown,
        situation,
        date,
        current,
    }
}

// The daily backup task as `scheduler.py` registers it: the prefix and the configured name. One
// outside ASCII cannot be compared with what the console tool prints, so it is not looked up.
fn task_name(config: &Yaml) -> Option<String> {
    let automation = value(Some(config), "automation")?;
    let prefix = text_or(automation, "task_prefix", "LocalVault")?;
    let daily = value(value(automation, "tasks")?, "daily_backup")?;
    let name = format!("{prefix} {}", text_or(daily, "name", "Daily Backup")?);
    name.is_ascii().then_some(name)
}

// Lines are `"\folder\name","next run","status"`; the status is in the Windows language.
fn find_task(list: &str, name: String) -> Scheduler {
    for line in list.lines() {
        let line = line.trim().trim_start_matches('"').trim_end_matches('"');
        let mut fields = line.split("\",\"");
        let task = fields.next().and_then(|path| path.rsplit('\\').next());
        if task.is_some_and(|task| task.eq_ignore_ascii_case(&name)) {
            let status = fields.nth(1).unwrap_or_default();
            let disabled = ["Disabled", "Desativad", "Desabilitad"]
                .iter()
                .any(|word| status.starts_with(word));
            return if disabled {
                Scheduler::Disabled(name)
            } else {
                Scheduler::Registered(name)
            };
        }
    }
    Scheduler::NotRegistered(name)
}

// Windows' own tool, by its full path, with fixed arguments: nothing from the vault reaches it.
#[cfg(windows)]
pub(crate) fn windows_tasks() -> Option<String> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let system = PathBuf::from(std::env::var_os("SystemRoot")?).join("System32");
    if !system.is_absolute() {
        return None;
    }
    let mut command = std::process::Command::new(system.join("schtasks.exe"));
    command
        .args(["/query", "/fo", "CSV", "/nh"])
        .current_dir(&system)
        .creation_flags(CREATE_NO_WINDOW);
    output_within(&mut command, TASK_DEADLINE)
        .map(|output| String::from_utf8_lossy(&output).into_owned())
}

// What the program printed, if it ended well in time. One that does not is killed.
#[cfg(windows)]
fn output_within(
    command: &mut std::process::Command,
    limit: std::time::Duration,
) -> Option<Vec<u8>> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + limit;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // Read aside, so a full pipe cannot stop the program nor the reading outlast the deadline.
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = stdout.read_to_end(&mut bytes).is_ok();
        let _ = sender.send(read.then_some(bytes));
    });
    let output = receiver.recv_timeout(limit).ok().flatten();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return output.filter(|_| status.success()),
            Ok(None) if output.is_some() && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn windows_tasks() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Vault(PathBuf);

    impl Vault {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("lvault-protection-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).expect("create synthetic vault");
            Self(fs::canonicalize(root).expect("canonical vault"))
        }

        fn write(&self, relative: &str, text: &str) {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().expect("parent")).expect("synthetic folder");
            fs::write(path, text).expect("synthetic file");
        }

        fn read(&self, tasks: &str) -> Protection {
            let index = Connection::open_in_memory().expect("memory index");
            read_protection(&self.0, &index, || Some(tasks.to_owned()))
        }
    }

    impl Drop for Vault {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn drill(status: &str, synthetic: bool, finished: &str) -> String {
        format!(
            r#"{{"schema": 1, "status": "{status}", "finished_at_utc": "{finished}",
  "fixture": {{"synthetic": {synthetic}, "temporary": true, "bounded": true, "real_backup": {real}}},
  "evidence": {{"synthetic": {synthetic}, "persisted": true, "run_id": "a1",
    "backup_manifest": {{"status": "unlinked"}}}}}}"#,
            real = !synthetic
        )
    }

    fn ago(days: i64) -> String {
        Connection::open_in_memory()
            .and_then(|index| {
                index.query_row(
                    "SELECT strftime('%Y-%m-%dT%H:%M:%S+00:00', 'now', ?1)",
                    [format!("{:+} days", -days)],
                    |row| row.get(0),
                )
            })
            .expect("synthetic time")
    }

    #[test]
    fn a_drill_counts_only_when_real_passed_and_recent() {
        let vault = Vault::new("drill");
        assert_eq!(vault.read("").drill, Drill::Missing);

        for (status, synthetic, days, expected) in [
            ("passed", false, 1, Drill::Current),
            ("passed", false, 91, Drill::Stale),
            ("passed", false, -1, Drill::Failed),
            ("failed", false, 1, Drill::Failed),
            ("passed", true, 1, Drill::Inconclusive),
            ("running", false, 1, Drill::Inconclusive),
        ] {
            vault.write(
                "reports/restore-drills/restore-drill-a.json",
                &drill(status, synthetic, &ago(days)),
            );
            assert_eq!(
                vault.read("").drill,
                expected,
                "{status} {synthetic} {days}"
            );
        }
    }

    #[test]
    fn a_damaged_or_hostile_record_is_never_current() {
        let vault = Vault::new("hostile");
        let deep = format!("{{\"a\": {}{}}}", "[".repeat(100_000), "]".repeat(100_000));
        for text in [
            "{",
            "status: passed",
            "{a: &x [1], b: *x}",
            deep.as_str(),
            r#"{"schema": 1, "status": "passed"}"#,
        ] {
            vault.write("reports/restore-drills/restore-drill-a.json", text);
            let protection = vault.read("");
            assert_eq!(protection.drill, Drill::Unreadable);
            assert!(protection.partial());
        }

        // Each of these differs from an approved record in one way the product refuses.
        let approved = drill("passed", false, &ago(1));
        let linked = |link: &str| approved.replace(r#"{"status": "unlinked"}"#, link);
        let digest = "a".repeat(64);
        let verified = |run: &str, version: &str, digest: &str| {
            linked(&format!(
                r#"{{"status": "verified", "run_id": {run}, "schema_version": {version}, "sha256": "{digest}"}}"#
            ))
        };
        for text in [
            approved.replace(r#""passed""#, r#""approved""#),
            approved.replace(r#""schema": 1"#, "schema: 1"),
            linked("[]"),
            linked(r#"{"status": "unlinked", "run_id": 1}"#),
            linked(r#"{"status": "failed"}"#),
            linked(r#"{"status": "not_run", "run_id": 0}"#),
            linked(r#"{"status": "verified"}"#),
            verified("\"1\"", "1", &digest),
            verified("1", "0", &digest),
            verified("1", "1", &"A".repeat(64)),
            verified("1", "1", "abc"),
        ] {
            vault.write("reports/restore-drills/restore-drill-a.json", &text);
            assert_eq!(vault.read("").drill, Drill::Unreadable, "{text}");
        }
        for text in [
            verified("1", "2", &digest),
            linked(r#"{"status": "failed", "run_id": 3}"#),
        ] {
            vault.write("reports/restore-drills/restore-drill-a.json", &text);
            assert_eq!(vault.read("").drill, Drill::Current, "{text}");
        }
    }

    #[test]
    fn a_replica_shows_what_its_manifest_says_without_claiming_it_was_checked() {
        let vault = Vault::new("replica");
        assert_eq!(vault.read("").replica, Replica::NotConfigured);

        vault.write("config/config.yaml", "replica: {destination: copy}");
        let destination = display(&vault.0.join("copy"));
        assert_eq!(
            vault.read("").replica,
            Replica::Unavailable(destination.clone())
        );

        vault.write(
            "copy/.localvault_replica_manifest.json",
            r#"{"schema": 2, "status": "completed",
  "operation": {"completed_at": "2026-01-02T03:04:05+00:00"}, "items": [{"path": "a & b.txt"}]}"#,
        );
        assert_eq!(
            vault.read("").replica,
            Replica::Recorded {
                destination,
                situation: "Concluída",
                date: Some("2026-01-02".to_owned()),
                current: false,
            }
        );

        vault.write(
            "copy/.localvault_replica_manifest.json",
            &format!(
                r#"{{"schema": 2, "status": "completed", "operation": {{"completed_at": "{}"}}}}"#,
                ago(1)
            ),
        );
        assert!(matches!(
            vault.read("").replica,
            Replica::Recorded { current: true, .. }
        ));
    }

    #[cfg(windows)]
    #[test]
    fn a_task_tool_that_does_not_answer_is_killed_and_counts_as_failed() {
        use std::process::Command;
        use std::time::{Duration, Instant};

        let system =
            PathBuf::from(std::env::var_os("SystemRoot").expect("Windows folder")).join("System32");
        let mut silent = Command::new(system.join("ping.exe"));
        silent.args(["-n", "30", "127.0.0.1"]);
        let started = Instant::now();

        assert_eq!(output_within(&mut silent, Duration::from_millis(500)), None);
        assert!(started.elapsed() < Duration::from_secs(10));

        let mut quick = Command::new(system.join("cmd.exe"));
        quick.args(["/C", "echo ok"]);
        let output = output_within(&mut quick, Duration::from_secs(20)).expect("an answer");
        assert!(output.starts_with(b"ok"));
    }

    #[test]
    fn a_manifest_that_is_not_json_is_never_a_completed_copy() {
        let vault = Vault::new("manifest-syntax");
        vault.write("config/config.yaml", "replica: {destination: copy}");

        for text in [
            r#"{"schema": 2, "status": "completed",}"#,
            "{schema: 2, status: completed}",
            "status: completed",
        ] {
            vault.write("copy/.localvault_replica_manifest.json", text);
            assert_eq!(vault.read("").replica, Replica::Unreadable, "{text}");
        }
    }

    #[test]
    fn a_network_replica_is_not_contacted_and_a_bad_configuration_is_reported() {
        let vault = Vault::new("network");
        vault.write(
            "config/config.yaml",
            r"replica: {destination: '\\server\share'}",
        );
        assert!(matches!(vault.read("").replica, Replica::NotChecked(_)));

        vault.write("config/config.yaml", "replica: [");
        let protection = vault.read("");
        assert_eq!(protection.replica, Replica::Unreadable);
        assert_eq!(protection.scheduler, Scheduler::NotChecked);
    }

    #[test]
    fn the_configuration_is_read_as_the_product_reads_it() {
        let vault = Vault::new("yaml11");
        vault.write("config/config.yaml", "replica: {destination: off}");
        assert_eq!(vault.read("").replica, Replica::NotConfigured);

        // A merge key could hide the destination, with or without an anchor.
        vault.write("config/config.yaml", "replica: {<<: {destination: copy}}");
        assert_eq!(vault.read("").replica, Replica::Unreadable);
    }

    #[test]
    fn the_daily_task_is_found_by_its_exact_name() {
        let vault = Vault::new("tasks");
        vault.write("config/config.yaml", "automation: {task_prefix: Meu}");
        let name = "Meu Daily Backup".to_owned();
        let list = |line: &str| format!("\"\\Outra\",\"N/A\",\"Ready\"\r\n{line}\r\n");

        for (line, expected) in [
            (
                r#""\Meu Daily Backup","25/12/2026 02:00:00","Pronto""#,
                Scheduler::Registered(name.clone()),
            ),
            (
                r#""\pasta\meu daily backup","N/A","Desativado""#,
                Scheduler::Disabled(name.clone()),
            ),
            (
                r#""\Meu Daily Backup 2","N/A","Ready""#,
                Scheduler::NotRegistered(name.clone()),
            ),
        ] {
            assert_eq!(vault.read(&list(line)).scheduler, expected);
        }
    }

    #[test]
    fn a_renamed_daily_task_is_looked_up_by_its_configured_name() {
        let vault = Vault::new("renamed-task");
        let list = r#""\LocalVault Backup diario","N/A","Ready""#;
        let configure = |name: &str| {
            let text = format!("automation: {{tasks: {{daily_backup: {{name: {name}}}}}}}");
            vault.write("config/config.yaml", &text);
            vault.read(list).scheduler
        };

        assert_eq!(
            configure("Backup diario"),
            Scheduler::Registered("LocalVault Backup diario".to_owned())
        );
        // A name the console tool could not print back is not reported as missing.
        assert_eq!(configure("Backup diário"), Scheduler::NotChecked);
    }

    #[test]
    fn a_task_list_that_cannot_be_read_is_not_reported_as_missing_task() {
        let vault = Vault::new("no-tasks");
        let index = Connection::open_in_memory().expect("memory index");

        let protection = read_protection(&vault.0, &index, || None);

        assert_eq!(protection.scheduler, Scheduler::Failed);
        assert!(protection.partial());
    }
}
