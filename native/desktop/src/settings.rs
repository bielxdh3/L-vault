//! Read-only port of the web `/setup` page and of the monitored sources of `/control`.
//!
//! The vault may come from someone else: its files are only read, never through a link, and no
//! value of the password record is kept.

use std::fs;
use std::io::{ErrorKind, Read as _};
use std::path::{Component, Path, PathBuf, Prefix};

use rusqlite::Connection;
use yaml_rust2::Yaml;

use crate::dashboard::DashboardError;
use crate::yaml;

const FILE_LIMIT: u64 = 1_048_576;
/// As the web page, which lists the first enabled tasks only.
pub const TASK_LIMIT: usize = 8;
/// Only the first sources are looked up: each one costs filesystem calls and a row on screen.
pub const SOURCE_LIMIT: usize = 20;
/// The longest text kept from one value of the configuration, in characters.
pub const TEXT_LIMIT: usize = 4096;
// Shown for a list or a mapping where the web page would print its Python form.
const NOT_TEXT: &str = "(valor não textual)";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FolderState {
    Found,
    Missing,
    /// A network or relative path, a link on the way or a failed lookup: nothing was followed.
    NotChecked,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Folder {
    pub path: String,
    pub state: FolderState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Task {
    pub name: String,
    pub frequency: String,
    pub time: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigData {
    pub host: String,
    pub port: i64,
    pub tls_enabled: bool,
    pub allow_lan: bool,
    pub gmail_api_enabled: bool,
    pub sources: Vec<Folder>,
    /// Configured sources beyond `SOURCE_LIMIT`.
    pub more_sources: usize,
    /// The first `TASK_LIMIT` enabled tasks, in the order the command line lists them.
    pub tasks: Vec<Task>,
    /// Enabled tasks beyond those.
    pub more_tasks: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettingsData {
    /// `None` when the password record could not be looked at.
    pub password_configured: Option<bool>,
    /// `None` when `config.yaml` exists and cannot be understood.
    pub config: Option<ConfigData>,
    pub inbox: Folder,
}

pub fn read_settings(root: &Path) -> Result<SettingsData, DashboardError> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    read_settings_with(root, home.map(PathBuf::from).as_deref())
}

fn read_settings_with(root: &Path, home: Option<&Path>) -> Result<SettingsData, DashboardError> {
    let root = fs::canonicalize(root).map_err(|_| DashboardError::RootUnavailable)?;
    if !root.is_dir() {
        return Err(DashboardError::RootUnavailable);
    }

    let password_configured = match vault_text(&root, &["config", "auth.json"]) {
        VaultFile::Text(text) => Some(is_password_record(&text)),
        VaultFile::Absent => Some(false),
        VaultFile::Refused => None,
    };
    let config = match vault_text(&root, &["config", "config.yaml"]) {
        VaultFile::Text(text) => parse_config(&text, home),
        // No file means every default.
        VaultFile::Absent => parse_config("", home),
        VaultFile::Refused => None,
    };
    let inbox = root.join("inbox").join("google_takeout");
    let inbox = Folder {
        state: folder_state(&root, Path::new("inbox/google_takeout")),
        path: display(&inbox),
    };

    Ok(SettingsData {
        password_configured,
        config,
        inbox,
    })
}

pub(crate) enum VaultFile {
    Text(String),
    Absent,
    /// A link, not a regular file, too large or unreadable.
    Refused,
}

pub(crate) fn vault_text(root: &Path, parts: &[&str]) -> VaultFile {
    let mut path = root.to_owned();
    let mut is_file = false;
    for part in parts {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(found) if found.is_symlink() => return VaultFile::Refused,
            Ok(found) => is_file = found.is_file(),
            Err(error) if error.kind() == ErrorKind::NotFound => return VaultFile::Absent,
            Err(_) => return VaultFile::Refused,
        }
    }
    if !is_file {
        return VaultFile::Refused;
    }
    let mut text = String::new();
    match fs::File::open(path).map(|file| file.take(FILE_LIMIT + 1).read_to_string(&mut text)) {
        Ok(Ok(length)) if length as u64 <= FILE_LIMIT => VaultFile::Text(text),
        _ => VaultFile::Refused,
    }
}

// Only whether the four fields are there, asked of a JSON object as `auth.py` asks: a whole, strict
// JSON file. SQLite's parser is the one at hand, and it bounds the nesting itself.
fn is_password_record(text: &str) -> bool {
    let Ok(memory) = Connection::open_in_memory() else {
        return false;
    };
    memory
        .query_row(
            "SELECT CASE WHEN json_valid(?1) THEN json_type(?1) = 'object'
                 AND json_type(?1, '$.salt') IS NOT NULL
                 AND json_type(?1, '$.password_hash') IS NOT NULL
                 AND json_type(?1, '$.session_secret') IS NOT NULL
                 AND json_type(?1, '$.session_version') IS NOT NULL
             ELSE 0 END",
            [text],
            |row| row.get(0),
        )
        .unwrap_or(false)
}

// `Some(None)` is an absent value; `None` is a section that is not a mapping.
pub(crate) fn value<'a>(mapping: Option<&'a Yaml>, key: &str) -> Option<Option<&'a Yaml>> {
    let Some(mapping) = mapping else {
        return Some(None);
    };
    mapping.as_hash()?;
    match &mapping[key] {
        Yaml::BadValue => Some(None),
        found => Some(Some(found)),
    }
}

// As Python's `str` prints a scalar. A list or a mapping is not shown as text.
fn python_str(value: &Yaml) -> Option<String> {
    match value {
        Yaml::String(text) | Yaml::Real(text) => Some(text.clone()),
        Yaml::Integer(number) => Some(number.to_string()),
        Yaml::Boolean(true) => Some("True".to_owned()),
        Yaml::Boolean(false) => Some("False".to_owned()),
        Yaml::Null => Some("None".to_owned()),
        _ => None,
    }
}

// Python's `bool`: what the web page and the command line ask of every flag.
fn truthy(value: &Yaml) -> bool {
    match value {
        Yaml::Boolean(flag) => *flag,
        Yaml::Integer(number) => *number != 0,
        Yaml::Real(text) => text.parse::<f64>() != Ok(0.0),
        Yaml::String(text) => !text.is_empty(),
        Yaml::Array(items) => !items.is_empty(),
        Yaml::Hash(hash) => !hash.is_empty(),
        _ => false,
    }
}

pub(crate) fn text_or(mapping: Option<&Yaml>, key: &str, default: &str) -> Option<String> {
    value(mapping, key)?.map_or_else(|| Some(default.to_owned()), python_str)
}

// A value that is only shown: cut at `TEXT_LIMIT`, and never a reason to refuse the configuration.
fn shown(value: &Yaml) -> String {
    let mut text = python_str(value).unwrap_or_else(|| NOT_TEXT.to_owned());
    if let Some((end, _)) = text.char_indices().nth(TEXT_LIMIT) {
        text.truncate(end);
        text.push('…');
    }
    text
}

fn shown_or(mapping: Option<&Yaml>, key: &str, default: &str) -> Option<String> {
    Some(value(mapping, key)?.map_or_else(|| default.to_owned(), shown))
}

fn flag_or(mapping: Option<&Yaml>, key: &str, default: bool) -> Option<bool> {
    Some(value(mapping, key)?.map_or(default, truthy))
}

// Python's `int`: a fraction is cut off, a text must hold a whole number.
fn port_or(mapping: Option<&Yaml>, default: i64) -> Option<i64> {
    match value(mapping, "port")? {
        None => Some(default),
        Some(Yaml::Integer(number)) => Some(*number),
        Some(Yaml::Boolean(flag)) => Some(i64::from(*flag)),
        Some(Yaml::Real(text)) => text.parse::<f64>().ok().map(|number| number as i64),
        Some(Yaml::String(text)) => text.trim().parse().ok(),
        Some(_) => None,
    }
}

fn parse_config(text: &str, home: Option<&Path>) -> Option<ConfigData> {
    let document = yaml::load_config(text.trim_start_matches('\u{feff}'))?;
    // `config.py` takes any empty value for an empty configuration.
    let config = match &document {
        Yaml::Hash(_) => Some(&document),
        other if !truthy(other) => None,
        _ => return None,
    };
    let viewer = value(config, "viewer")?;
    // Only the sources that are shown are converted and looked up.
    let (sources, more_sources) =
        match value(value(config, "source_sync")?, "google_takeout_sources")? {
            None => (
                home.map(|home| display(&home.join("Downloads")))
                    .into_iter()
                    .collect(),
                0,
            ),
            Some(Yaml::Array(items)) => (
                items
                    .iter()
                    .take(SOURCE_LIMIT)
                    .map(shown)
                    .collect::<Vec<_>>(),
                items.len().saturating_sub(SOURCE_LIMIT),
            ),
            Some(_) => return None,
        };
    let (tasks, more_tasks) = parse_tasks(value(value(config, "automation")?, "tasks")?)?;

    Some(ConfigData {
        host: shown_or(viewer, "host", "127.0.0.1")?,
        port: port_or(viewer, 8787)?,
        tls_enabled: flag_or(viewer, "tls_enabled", false)?,
        allow_lan: flag_or(viewer, "allow_lan", false)?,
        gmail_api_enabled: flag_or(value(config, "gmail")?, "api_enabled", false)?,
        more_sources,
        sources: sources
            .into_iter()
            .map(|path| Folder {
                // A path that had to be cut is not the one configured, so it is not looked up.
                state: if path.chars().count() > TEXT_LIMIT {
                    FolderState::NotChecked
                } else {
                    source_state(&path, home)
                },
                path,
            })
            .collect(),
        tasks,
        more_tasks,
    })
}

// The defaults of `config.py`: key, enabled, name, frequency and time.
const DEFAULT_TASKS: [(&str, bool, &str, &str, &str); 5] = [
    ("daily_backup", true, "Daily Backup", "daily", "02:00"),
    (
        "weekly_takeout",
        true,
        "Weekly Takeout Import",
        "weekly",
        "03:00",
    ),
    ("verify_weekly", true, "Verify Weekly", "weekly", "04:00"),
    (
        "restore_drill",
        false,
        "Weekly Restore Drill",
        "weekly",
        "05:00",
    ),
    (
        "disk_clone",
        false,
        "Legacy Bootable Disk Clone",
        "daily",
        "03:00",
    ),
];

#[derive(Default)]
struct Tasks {
    shown: Vec<Task>,
    more: usize,
}

impl Tasks {
    // As the web page, only an enabled task has its other fields read, and only a shown one.
    fn add(
        &mut self,
        changes: Option<&Yaml>,
        enabled: bool,
        [name, frequency, time]: [&str; 3],
    ) -> Option<()> {
        if !flag_or(changes, "enabled", enabled)? {
            return Some(());
        }
        if self.shown.len() == TASK_LIMIT {
            self.more += 1;
            return Some(());
        }
        self.shown.push(Task {
            name: shown_or(changes, "name", name)?,
            frequency: shown_or(changes, "frequency", frequency)?,
            time: shown_or(changes, "time", time)?,
        });
        Some(())
    }
}

// The defaults, changed or extended by what the vault configures, in one pass over each. Every
// configured task has to be a mapping, as `scheduler.py` requires.
fn parse_tasks(configured: Option<&Yaml>) -> Option<(Vec<Task>, usize)> {
    let configured = match configured {
        Some(configured) => Some(configured.as_hash()?),
        None => None,
    };
    let mut tasks = Tasks::default();
    for (key, enabled, name, frequency, time) in DEFAULT_TASKS {
        let changes = configured.and_then(|all| all.get(&Yaml::String(key.to_owned())));
        tasks.add(changes, enabled, [name, frequency, time])?;
    }
    for (key, changes) in configured.into_iter().flatten() {
        let default = |name: &str| DEFAULT_TASKS.iter().any(|task| task.0 == name);
        if !key.as_str().is_some_and(default) {
            tasks.add(Some(changes), true, [&shown(key), "daily", "03:00"])?;
        }
    }
    Some((tasks.shown, tasks.more))
}

// Only folders on a local drive are looked at: merely resolving a network path contacts it.
pub(crate) fn source_state(value: &str, home: Option<&Path>) -> FolderState {
    source_state_with(value, home, is_network_drive)
}

// A drive letter mapped to a share looks local in the path; Windows knows what is behind it.
#[cfg(windows)]
fn is_network_drive(letter: u8) -> bool {
    const DRIVE_REMOTE: u32 = 4;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }

    let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: `root` is a NUL-terminated string that outlives the call.
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
}

#[cfg(not(windows))]
fn is_network_drive(_letter: u8) -> bool {
    false
}

// The tests replace the drive lookup.
fn source_state_with(
    value: &str,
    home: Option<&Path>,
    is_network_drive: impl Fn(u8) -> bool,
) -> FolderState {
    let expanded = match value.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            let Some(home) = home else {
                return FolderState::NotChecked;
            };
            home.join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(value),
    };
    if !expanded.is_absolute() {
        return FolderState::NotChecked;
    }
    let mut base = PathBuf::new();
    let mut rest = PathBuf::new();
    for component in expanded.components() {
        match component {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)
                    if !is_network_drive(letter) =>
                {
                    base.push(component);
                }
                _ => return FolderState::NotChecked,
            },
            Component::RootDir => base.push(component),
            _ => rest.push(component),
        }
    }
    folder_state(&base, &rest)
}

// Looks at each step below `base` without following it, so a link is never resolved.
fn folder_state(base: &Path, below: &Path) -> FolderState {
    let mut path = base.to_owned();
    let mut is_dir = true;
    for component in below.components() {
        if !matches!(component, Component::Normal(_)) {
            return FolderState::NotChecked;
        }
        path.push(component);
        match fs::symlink_metadata(&path) {
            Ok(found) if found.is_symlink() => return FolderState::NotChecked,
            Ok(found) => is_dir = found.is_dir(),
            Err(error) if error.kind() == ErrorKind::NotFound => return FolderState::Missing,
            Err(_) => return FolderState::NotChecked,
        }
    }
    if is_dir {
        FolderState::Found
    } else {
        FolderState::Missing
    }
}

// Without the Windows verbatim prefix that `canonicalize` adds.
pub(crate) fn display(path: &Path) -> String {
    let text = path.display().to_string();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => rest.to_owned(),
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_drive_letter_mapped_to_a_share_is_not_looked_up() {
        let folder = std::env::temp_dir();
        let folder = folder.to_str().expect("temp path");

        let mapped = source_state_with(folder, None, |_| true);
        let local = source_state_with(folder, None, |_| false);

        assert_eq!(mapped, FolderState::NotChecked);
        assert_eq!(local, FolderState::Found);
    }

    #[test]
    fn a_tilde_source_and_the_default_downloads_are_looked_up_in_the_home_folder() {
        let home =
            std::env::temp_dir().join(format!("lvault-settings-home-{}", std::process::id()));
        fs::create_dir_all(home.join("Downloads")).expect("create synthetic home");
        let home = fs::canonicalize(home).expect("canonical home");

        let tilde = source_state("~/Downloads", Some(&home));
        let defaults = parse_config("", Some(&home)).expect("defaults");
        let _ = fs::remove_dir_all(&home);

        assert_eq!(tilde, FolderState::Found);
        assert_eq!(defaults.sources.len(), 1);
        assert_eq!(defaults.sources[0].state, FolderState::Found);
    }
}
