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
/// Only the first configured tasks are shown and editable in the desktop screen.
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
    pub key: String,
    pub enabled: bool,
    pub name: String,
    pub frequency: String,
    pub time: String,
    pub days: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NullTextFields {
    pub host: bool,
    pub tls_certfile: bool,
    pub tls_keyfile: bool,
    pub gmail_credentials_file: bool,
    pub gmail_token_file: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskDraft {
    pub key: String,
    pub enabled: bool,
    pub name: String,
    pub frequency: String,
    pub time: String,
    pub days_text: String,
}

impl From<&Task> for TaskDraft {
    fn from(task: &Task) -> Self {
        Self {
            key: task.key.clone(),
            enabled: task.enabled,
            name: task.name.clone(),
            frequency: task.frequency.clone(),
            time: task.time.clone(),
            days_text: task.days.join(", "),
        }
    }
}

impl TaskDraft {
    fn days(&self) -> Vec<String> {
        self.days_text
            .split(',')
            .map(str::trim)
            .filter(|day| !day.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigData {
    pub host: String,
    pub port: i64,
    pub tls_enabled: bool,
    pub allow_lan: bool,
    pub tls_certfile: String,
    pub tls_keyfile: String,
    pub null_text_fields: NullTextFields,
    pub gmail_api_enabled: bool,
    pub gmail_credentials_file: String,
    pub gmail_token_file: String,
    pub source_sync_enabled: bool,
    pub text_index_enabled: bool,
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettingsDraft {
    pub host: String,
    pub port: String,
    pub tls_enabled: bool,
    pub allow_lan: bool,
    pub tls_certfile: String,
    pub tls_keyfile: String,
    pub gmail_api_enabled: bool,
    pub gmail_credentials_file: String,
    pub gmail_token_file: String,
    pub source_sync_enabled: bool,
    pub text_index_enabled: bool,
    pub sources: Vec<String>,
    pub more_sources: usize,
    pub tasks: Vec<TaskDraft>,
    pub more_tasks: usize,
}

impl SettingsDraft {
    pub fn from_config(config: &ConfigData, root: &Path) -> Self {
        let default_credentials = display(&root.join("config/google_oauth_client_secret.json"));
        let default_token = display(&root.join("config/gmail_token.json"));
        Self {
            host: if config.null_text_fields.host {
                "127.0.0.1".to_owned()
            } else {
                config.host.clone()
            },
            port: config.port.to_string(),
            tls_enabled: config.tls_enabled,
            allow_lan: config.allow_lan,
            tls_certfile: if config.null_text_fields.tls_certfile {
                String::new()
            } else {
                config.tls_certfile.clone()
            },
            tls_keyfile: if config.null_text_fields.tls_keyfile {
                String::new()
            } else {
                config.tls_keyfile.clone()
            },
            gmail_api_enabled: config.gmail_api_enabled,
            gmail_credentials_file: if config.null_text_fields.gmail_credentials_file {
                default_credentials
            } else {
                config.gmail_credentials_file.clone()
            },
            gmail_token_file: if config.null_text_fields.gmail_token_file {
                default_token
            } else {
                config.gmail_token_file.clone()
            },
            source_sync_enabled: config.source_sync_enabled,
            text_index_enabled: config.text_index_enabled,
            sources: config
                .sources
                .iter()
                .map(|source| source.path.clone())
                .collect(),
            more_sources: config.more_sources,
            tasks: config.tasks.iter().map(TaskDraft::from).collect(),
            more_tasks: config.more_tasks,
        }
    }

    pub fn to_json(&self) -> Result<String, &'static str> {
        let port = self
            .port
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
            .ok_or("A porta deve ser um nÃºmero entre 1 e 65535.")?;
        if self.host.trim().is_empty() || self.host.chars().count() > TEXT_LIMIT {
            return Err("Informe um endereÃ§o de painel vÃ¡lido.");
        }
        if self.tls_certfile.chars().count() > TEXT_LIMIT
            || self.tls_keyfile.chars().count() > TEXT_LIMIT
            || self.gmail_credentials_file.chars().count() > TEXT_LIMIT
            || self.gmail_token_file.chars().count() > TEXT_LIMIT
        {
            return Err("O caminho de credencial Ã© longo demais.");
        }
        if self.sources.len() > SOURCE_LIMIT
            || (self.more_sources > 0 && self.sources.len() != SOURCE_LIMIT)
            || self
                .sources
                .iter()
                .any(|path| path.trim().is_empty() || path.chars().count() > TEXT_LIMIT)
        {
            return Err("Revise as fontes do Takeout antes de salvar.");
        }
        if self.tasks.len() > TASK_LIMIT {
            return Err("HÃ¡ tarefas demais para editar nesta tela.");
        }
        for task in &self.tasks {
            let days = task.days();
            if task.key.is_empty()
                || task.key.chars().count() > TEXT_LIMIT
                || task.name.trim().is_empty()
                || task.name.chars().count() > TEXT_LIMIT
                || !matches!(task.frequency.as_str(), "daily" | "weekly")
                || !valid_time(&task.time)
                || (task.frequency == "weekly" && days.is_empty())
                || days.iter().any(|day| {
                    !matches!(
                        day.as_str(),
                        "Sunday"
                            | "Monday"
                            | "Tuesday"
                            | "Wednesday"
                            | "Thursday"
                            | "Friday"
                            | "Saturday"
                    )
                })
            {
                return Err("Revise o nome, frequÃªncia, horÃ¡rio e dias da tarefa.");
            }
        }

        let mut output = String::from("{\"viewer\":{\"host\":");
        json_string(&mut output, &self.host);
        output.push_str(&format!(
            ",\"port\":{port},\"tls_enabled\":{},\"allow_lan\":{},\"tls_certfile\":",
            self.tls_enabled, self.allow_lan
        ));
        json_string(&mut output, &self.tls_certfile);
        output.push_str(",\"tls_keyfile\":");
        json_string(&mut output, &self.tls_keyfile);
        output.push_str(&format!(
            "}},\"gmail\":{{\"api_enabled\":{},\"credentials_file\":",
            self.gmail_api_enabled
        ));
        json_string(&mut output, &self.gmail_credentials_file);
        output.push_str(",\"token_file\":");
        json_string(&mut output, &self.gmail_token_file);
        output.push_str(&format!(
            "}},\"source_sync\":{{\"enabled\":{},\"google_takeout_sources\":[",
            self.source_sync_enabled
        ));
        for (index, source) in self.sources.iter().enumerate() {
            if index > 0 {
                output.push(',');
            }
            json_string(&mut output, source);
        }
        output.push_str("]},\"semantic_archive\":{\"text_index_enabled\":");
        output.push_str(if self.text_index_enabled {
            "true"
        } else {
            "false"
        });
        output.push_str("},\"automation\":{\"tasks\":[");
        for (index, task) in self.tasks.iter().enumerate() {
            if index > 0 {
                output.push(',');
            }
            let days = task.days();
            output.push_str("{\"key\":");
            json_string(&mut output, &task.key);
            output.push_str(&format!(",\"enabled\":{},\"name\":", task.enabled));
            json_string(&mut output, &task.name);
            output.push_str(",\"frequency\":");
            json_string(&mut output, &task.frequency);
            output.push_str(",\"time\":");
            json_string(&mut output, &task.time);
            output.push_str(",\"days\":[");
            for (day_index, day) in days.iter().enumerate() {
                if day_index > 0 {
                    output.push(',');
                }
                json_string(&mut output, day);
            }
            output.push_str("]}");
        }
        output.push_str("]}}");
        if output.len() > 256 * 1024 {
            return Err("O formulario de configuracao e grande demais para salvar.");
        }
        Ok(output)
    }
}

pub(crate) fn json_string(output: &mut String, value: &str) {
    use std::fmt::Write as _;

    output.push('"');
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\u{08}' => output.push_str("\\b"),
            '\u{0c}' => output.push_str("\\f"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            character if character <= '\u{1f}' => {
                let _ = write!(output, "\\u{:04x}", u32::from(character));
            }
            character => output.push(character),
        }
    }
    output.push('"');
}

fn valid_time(value: &str) -> bool {
    let Some((hour, minute)) = value.split_once(':') else {
        return false;
    };
    hour.len() == 2
        && minute.len() == 2
        && hour.parse::<u8>().is_ok_and(|hour| hour <= 23)
        && minute.parse::<u8>().is_ok_and(|minute| minute <= 59)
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
        VaultFile::Text(text) => parse_config(&text, home, &root),
        // No file means every default.
        VaultFile::Absent => parse_config("", home, &root),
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

// `auto_takeout` moves the Takeout ZIPs from their source folders only when
// `safety.never_delete_sources` is false in Python's `bool()` sense.
pub(crate) fn takeout_moves_sources(root: &Path) -> bool {
    let VaultFile::Text(text) = vault_text(root, &["config", "config.yaml"]) else {
        return false;
    };
    let Some(document) = yaml::load_config(text.trim_start_matches('\u{feff}')) else {
        return false;
    };
    let safety = match &document {
        Yaml::Hash(_) => match &document["safety"] {
            safety @ Yaml::Hash(_) => safety,
            _ => return false,
        },
        _ => return false,
    };
    match &safety["never_delete_sources"] {
        Yaml::BadValue => false,
        value => !truthy(value),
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

fn is_null(mapping: Option<&Yaml>, key: &str) -> Option<bool> {
    Some(matches!(value(mapping, key)?, Some(Yaml::Null)))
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
        Some(Yaml::Real(text)) => text
            .parse::<f64>()
            .ok()
            .filter(|number| number.abs() < i64::MAX as f64)
            .map(|number| number as i64),
        Some(Yaml::String(text)) => python_int(text),
        Some(_) => None,
    }
}

// The zero of each run of ten decimal digits (Unicode 16.0.0, category Nd), all of which
// Python's `int` reads.
const DIGIT_ZEROS: [u32; 76] = [
    0x30, 0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66,
    0xde6, 0xe50, 0xed0, 0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90,
    0x1b50, 0x1bb0, 0x1c40, 0x1c50, 0xa620, 0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10,
    0x104a0, 0x10d30, 0x10d40, 0x11066, 0x110f0, 0x11136, 0x111d0, 0x112f0, 0x11450, 0x114d0,
    0x11650, 0x116c0, 0x116d0, 0x116da, 0x11730, 0x118e0, 0x11950, 0x11bf0, 0x11c50, 0x11d50,
    0x11da0, 0x11f50, 0x16130, 0x16a60, 0x16ac0, 0x16b50, 0x16d70, 0x1ccf0, 0x1d7ce, 0x1d7d8,
    0x1d7e2, 0x1d7ec, 0x1d7f6, 0x1e140, 0x1e2f0, 0x1e4f0, 0x1e5f1, 0x1e950, 0x1fbf0,
];

fn digit_value(character: char) -> Option<i64> {
    let code = u32::from(character);
    DIGIT_ZEROS
        .iter()
        .find_map(|zero| code.checked_sub(*zero).filter(|value| *value < 10))
        .map(i64::from)
}

// Python's `int` of a text: spaces around it, a sign and single underscores between digits.
fn python_int(text: &str) -> Option<i64> {
    let text = text.trim();
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let sign = if text.starts_with('-') { -1 } else { 1 };
    digits.split('_').try_fold(0_i64, |total, group| {
        if group.is_empty() {
            return None;
        }
        group.chars().try_fold(total, |total, character| {
            total
                .checked_mul(10)?
                .checked_add(sign * digit_value(character)?)
        })
    })
}

fn parse_config(text: &str, home: Option<&Path>, root: &Path) -> Option<ConfigData> {
    let document = yaml::load_config(text.trim_start_matches('\u{feff}'))?;
    // `config.py` takes any empty value for an empty configuration.
    let config = match &document {
        Yaml::Hash(_) => Some(&document),
        other if !truthy(other) => None,
        _ => return None,
    };
    let viewer = value(config, "viewer")?;
    let gmail = value(config, "gmail")?;
    let source_sync = value(config, "source_sync")?;
    let semantic_archive = value(config, "semantic_archive")?;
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
    let default_credentials = display(&root.join("config/google_oauth_client_secret.json"));
    let default_token = display(&root.join("config/gmail_token.json"));

    Some(ConfigData {
        host: shown_or(viewer, "host", "127.0.0.1")?,
        port: port_or(viewer, 8787)?,
        tls_enabled: flag_or(viewer, "tls_enabled", false)?,
        allow_lan: flag_or(viewer, "allow_lan", false)?,
        tls_certfile: shown_or(viewer, "tls_certfile", "")?,
        tls_keyfile: shown_or(viewer, "tls_keyfile", "")?,
        null_text_fields: NullTextFields {
            host: is_null(viewer, "host")?,
            tls_certfile: is_null(viewer, "tls_certfile")?,
            tls_keyfile: is_null(viewer, "tls_keyfile")?,
            gmail_credentials_file: is_null(gmail, "credentials_file")?,
            gmail_token_file: is_null(gmail, "token_file")?,
        },
        gmail_api_enabled: flag_or(gmail, "api_enabled", false)?,
        gmail_credentials_file: shown_or(gmail, "credentials_file", &default_credentials)?,
        gmail_token_file: shown_or(gmail, "token_file", &default_token)?,
        source_sync_enabled: flag_or(source_sync, "enabled", true)?,
        text_index_enabled: flag_or(semantic_archive, "text_index_enabled", false)?,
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

// The defaults of `config.py`: key, enabled, name, frequency, time and days.
const DEFAULT_TASKS: [(&str, bool, &str, &str, &str, &[&str]); 5] = [
    ("daily_backup", true, "Daily Backup", "daily", "02:00", &[]),
    (
        "weekly_takeout",
        true,
        "Weekly Takeout Import",
        "weekly",
        "03:00",
        &["Sunday"],
    ),
    (
        "verify_weekly",
        true,
        "Verify Weekly",
        "weekly",
        "04:00",
        &["Sunday"],
    ),
    (
        "restore_drill",
        false,
        "Weekly Restore Drill",
        "weekly",
        "05:00",
        &["Sunday"],
    ),
    (
        "disk_clone",
        false,
        "Legacy Bootable Disk Clone",
        "daily",
        "03:00",
        &[],
    ),
];

#[derive(Default)]
struct Tasks {
    shown: Vec<Task>,
    more: usize,
}

impl Tasks {
    fn add(
        &mut self,
        key: &str,
        changes: Option<&Yaml>,
        enabled: bool,
        [name, frequency, time]: [&str; 3],
        days: &[&str],
    ) -> Option<()> {
        let enabled = flag_or(changes, "enabled", enabled)?;
        if self.shown.len() == TASK_LIMIT {
            self.more += 1;
            return Some(());
        }
        self.shown.push(Task {
            key: key.to_owned(),
            enabled,
            name: shown_or(changes, "name", name)?,
            frequency: shown_or(changes, "frequency", frequency)?,
            time: shown_or(changes, "time", time)?,
            days: days_or(changes, days)?,
        });
        Some(())
    }
}

fn days_or(mapping: Option<&Yaml>, default: &[&str]) -> Option<Vec<String>> {
    match value(mapping, "days")? {
        None => Some(default.iter().map(|day| (*day).to_owned()).collect()),
        Some(Yaml::Array(days)) => days.iter().map(python_str).collect(),
        Some(_) => None,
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
    for (key, enabled, name, frequency, time, days) in DEFAULT_TASKS {
        let changes = configured.and_then(|all| all.get(&Yaml::String(key.to_owned())));
        tasks.add(key, changes, enabled, [name, frequency, time], days)?;
    }
    for (key, changes) in configured.into_iter().flatten() {
        let default = |name: &str| DEFAULT_TASKS.iter().any(|task| task.0 == name);
        if !key.as_str().is_some_and(default) {
            tasks.add(
                &shown(key),
                Some(changes),
                true,
                [&shown(key), "daily", "03:00"],
                &[],
            )?;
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
    // With nothing below it, as for a drive on its own, the base is what has to be there.
    if below.as_os_str().is_empty() {
        match fs::symlink_metadata(&path) {
            Ok(found) if found.is_symlink() => return FolderState::NotChecked,
            Ok(found) => is_dir = found.is_dir(),
            Err(error) if error.kind() == ErrorKind::NotFound => return FolderState::Missing,
            Err(_) => return FolderState::NotChecked,
        }
    }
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

    #[cfg(windows)]
    #[test]
    fn a_drive_root_is_found_only_when_the_drive_is_there() {
        let look = |path: &str| source_state_with(path, None, |_| false);
        let present = std::env::temp_dir();
        let present = present.to_str().expect("temp path").chars().next();
        let present = present.expect("drive letter");
        let absent = ('D'..='Z')
            .rev()
            .find(|letter| fs::metadata(format!("{letter}:\\")).is_err())
            .expect("a letter without a drive");

        assert_eq!(look(&format!("{present}:\\")), FolderState::Found);
        for path in [
            format!("{absent}:\\"),
            format!("{absent}:/"),
            format!("\\\\?\\{absent}:\\"),
            format!("{absent}:\\folder"),
        ] {
            assert_eq!(look(&path), FolderState::Missing, "{path}");
        }
        // None of these names a place without asking what the current drive or folder is, or a
        // server.
        for path in [
            format!("{absent}:"),
            format!("{absent}:folder"),
            format!("{present}:"),
            "\\folder".to_owned(),
            "\\\\server.invalid\\share".to_owned(),
            "\\\\server.invalid\\share\\".to_owned(),
        ] {
            assert_eq!(look(&path), FolderState::NotChecked, "{path}");
        }
    }

    #[test]
    fn a_tilde_source_and_the_default_downloads_are_looked_up_in_the_home_folder() {
        let home =
            std::env::temp_dir().join(format!("lvault-settings-home-{}", std::process::id()));
        fs::create_dir_all(home.join("Downloads")).expect("create synthetic home");
        let home = fs::canonicalize(home).expect("canonical home");

        let tilde = source_state("~/Downloads", Some(&home));
        let defaults = parse_config("", Some(&home), &home).expect("defaults");
        let _ = fs::remove_dir_all(&home);

        assert_eq!(tilde, FolderState::Found);
        assert_eq!(defaults.sources.len(), 1);
        assert_eq!(defaults.sources[0].state, FolderState::Found);
    }

    // Each row was produced by PyYAML: `safe_load` of `port: <text>`, then `bool()`, `int()` and
    // `str()` of the value, as the web page and the command line apply them. `None` is a document
    // `safe_load` refuses.
    #[test]
    fn a_textual_port_takes_any_decimal_digit_as_int_does() {
        for (text, port) in [
            ("\u{669}\u{660}\u{660}\u{660}", Some(9000)),
            ("-\u{ff19}_\u{966}", Some(-90)),
            ("\u{1d7d7}0", Some(90)),
            // Numbers that are not decimal digits, as `int()` also refuses them.
            ("\u{b2}", None),
            ("\u{2168}", None),
            ("9223372036854775807", Some(i64::MAX)),
            ("-9223372036854775808", Some(i64::MIN)),
            ("9223372036854775808", None),
        ] {
            assert_eq!(python_int(text), port, "{text:?}");
        }
    }

    #[test]
    fn scalars_resolve_and_convert_as_pyyaml_and_the_command_line_do() {
        let cases: &[(&str, Option<(bool, Option<i64>, &str)>)] = &[
            ("", Some((false, None, "None"))),
            ("~", Some((false, None, "None"))),
            ("null", Some((false, None, "None"))),
            ("Null", Some((false, None, "None"))),
            ("NULL", Some((false, None, "None"))),
            ("nULL", Some((true, None, "nULL"))),
            ("none", Some((true, None, "none"))),
            ("None", Some((true, None, "None"))),
            ("yes", Some((true, Some(1), "True"))),
            ("Yes", Some((true, Some(1), "True"))),
            ("YES", Some((true, Some(1), "True"))),
            ("no", Some((false, Some(0), "False"))),
            ("No", Some((false, Some(0), "False"))),
            ("NO", Some((false, Some(0), "False"))),
            ("true", Some((true, Some(1), "True"))),
            ("True", Some((true, Some(1), "True"))),
            ("TRUE", Some((true, Some(1), "True"))),
            ("false", Some((false, Some(0), "False"))),
            ("False", Some((false, Some(0), "False"))),
            ("FALSE", Some((false, Some(0), "False"))),
            ("on", Some((true, Some(1), "True"))),
            ("On", Some((true, Some(1), "True"))),
            ("ON", Some((true, Some(1), "True"))),
            ("off", Some((false, Some(0), "False"))),
            ("Off", Some((false, Some(0), "False"))),
            ("OFF", Some((false, Some(0), "False"))),
            ("y", Some((true, None, "y"))),
            ("n", Some((true, None, "n"))),
            ("yEs", Some((true, None, "yEs"))),
            ("oN", Some((true, None, "oN"))),
            ("0", Some((false, Some(0), "0"))),
            ("-0", Some((false, Some(0), "0"))),
            ("+0", Some((false, Some(0), "0"))),
            ("7", Some((true, Some(7), "7"))),
            ("-7", Some((true, Some(-7), "-7"))),
            ("+7", Some((true, Some(7), "7"))),
            ("9_000", Some((true, Some(9000), "9000"))),
            ("9__000", Some((true, Some(9000), "9000"))),
            ("9000_", Some((true, Some(9000), "9000"))),
            ("_9000", Some((true, None, "_9000"))),
            ("007", Some((true, Some(7), "7"))),
            ("010", Some((true, Some(8), "8"))),
            ("-010", Some((true, Some(-8), "-8"))),
            ("08", Some((true, Some(8), "08"))),
            ("0_", Some((false, Some(0), "0"))),
            ("0_7", Some((true, Some(7), "7"))),
            ("00", Some((false, Some(0), "0"))),
            ("0b101", Some((true, Some(5), "5"))),
            ("-0b1_1", Some((true, Some(-3), "-3"))),
            ("0B1", Some((true, None, "0B1"))),
            ("0x1F", Some((true, Some(31), "31"))),
            ("+0x1f", Some((true, Some(31), "31"))),
            ("0x_1", Some((true, Some(1), "1"))),
            ("0X1F", Some((true, None, "0X1F"))),
            ("0o17", Some((true, None, "0o17"))),
            ("1 000", Some((true, None, "1 000"))),
            ("1:30", Some((true, Some(90), "90"))),
            ("-1:30", Some((true, Some(-90), "-90"))),
            ("+1:30", Some((true, Some(90), "90"))),
            ("190:20:30", Some((true, Some(685230), "685230"))),
            ("1_0:30", Some((true, Some(630), "630"))),
            ("1:5", Some((true, Some(65), "65"))),
            ("1:05", Some((true, Some(65), "65"))),
            ("1:60", Some((true, None, "1:60"))),
            ("1:99", Some((true, None, "1:99"))),
            ("0:30", Some((true, None, "0:30"))),
            ("02:00", Some((true, None, "02:00"))),
            ("1:3_0", Some((true, None, "1:3_0"))),
            ("1:30.5", Some((true, Some(90), "90.5"))),
            ("-1:30.5", Some((true, Some(-90), "-90.5"))),
            ("1:30.", Some((true, Some(90), "90.0"))),
            ("0:30.5", Some((true, Some(30), "30.5"))),
            ("1.5", Some((true, Some(1), "1.5"))),
            ("-1.5", Some((true, Some(-1), "-1.5"))),
            ("+1.5", Some((true, Some(1), "1.5"))),
            ("1.50", Some((true, Some(1), "1.5"))),
            ("2.0", Some((true, Some(2), "2.0"))),
            ("0.0", Some((false, Some(0), "0.0"))),
            ("-0.0", Some((false, Some(0), "-0.0"))),
            ("0.", Some((false, Some(0), "0.0"))),
            ("1.", Some((true, Some(1), "1.0"))),
            ("1._", Some((true, Some(1), "1.0"))),
            ("1_000.5", Some((true, Some(1000), "1000.5"))),
            (".5", Some((true, Some(0), "0.5"))),
            ("+.5", Some((true, None, "+.5"))),
            ("-.5", Some((true, None, "-.5"))),
            ("._5", Some((true, None, "._5"))),
            (".", Some((true, None, "."))),
            ("0.0e0", Some((true, None, "0.0e0"))),
            ("0.0e+0", Some((false, Some(0), "0.0"))),
            ("0.0e-0", Some((false, Some(0), "0.0"))),
            ("0.0E+0", Some((false, Some(0), "0.0"))),
            ("1.5e3", Some((true, None, "1.5e3"))),
            ("1.5e+3", Some((true, Some(1500), "1500.0"))),
            ("1.5E-3", Some((true, Some(0), "0.0015"))),
            ("1e5", Some((true, None, "1e5"))),
            ("1e+5", Some((true, None, "1e+5"))),
            ("0e0", Some((true, None, "0e0"))),
            (".5e+1", Some((true, Some(5), "5.0"))),
            (".5e1", Some((true, None, ".5e1"))),
            ("1.0e+20", Some((true, None, "1e+20"))),
            ("1.0e-7", Some((true, Some(0), "1e-07"))),
            ("9000.9", Some((true, Some(9000), "9000.9"))),
            (".inf", Some((true, None, "inf"))),
            (".Inf", Some((true, None, "inf"))),
            (".INF", Some((true, None, "inf"))),
            ("-.inf", Some((true, None, "-inf"))),
            ("+.INF", Some((true, None, "inf"))),
            (".iNf", Some((true, None, ".iNf"))),
            (".nan", Some((true, None, "nan"))),
            (".NaN", Some((true, None, "nan"))),
            (".NAN", Some((true, None, "nan"))),
            ("-.nan", Some((true, None, "-.nan"))),
            ("inf", Some((true, None, "inf"))),
            ("nan", Some((true, None, "nan"))),
            ("''", Some((false, None, ""))),
            ("' '", Some((true, None, " "))),
            ("'0'", Some((true, Some(0), "0"))),
            ("'no'", Some((true, None, "no"))),
            ("'false'", Some((true, None, "false"))),
            ("'off'", Some((true, None, "off"))),
            ("'null'", Some((true, None, "null"))),
            ("'~'", Some((true, None, "~"))),
            ("'9000'", Some((true, Some(9000), "9000"))),
            ("' 9000 '", Some((true, Some(9000), " 9000 "))),
            ("'9_000'", Some((true, Some(9000), "9_000"))),
            ("'9__000'", Some((true, None, "9__000"))),
            ("'_9000'", Some((true, None, "_9000"))),
            ("'9000_'", Some((true, None, "9000_"))),
            ("'+9000'", Some((true, Some(9000), "+9000"))),
            ("'-9000'", Some((true, Some(-9000), "-9000"))),
            ("'+_9'", Some((true, None, "+_9"))),
            ("'007'", Some((true, Some(7), "007"))),
            ("'0x1F'", Some((true, None, "0x1F"))),
            ("'0b1'", Some((true, None, "0b1"))),
            ("'1:30'", Some((true, None, "1:30"))),
            ("'9000.0'", Some((true, None, "9000.0"))),
            ("'1e3'", Some((true, None, "1e3"))),
            ("'- 1'", Some((true, None, "- 1"))),
            ("'+'", Some((true, None, "+"))),
            ("'1 0'", Some((true, None, "1 0"))),
            ("\"\\t9000\\n\"", Some((true, Some(9000), "\t9000\n"))),
            ("'yes'", Some((true, None, "yes"))),
            ("'９０００'", Some((true, Some(9000), "９０００"))),
            ("abc", Some((true, None, "abc"))),
            ("127.0.0.1", Some((true, None, "127.0.0.1"))),
            ("1.2.3", Some((true, None, "1.2.3"))),
            ("08.5", Some((true, Some(8), "8.5"))),
            ("-", None),
            ("+", Some((true, None, "+"))),
            ("=", None),
            ("0b_", None),
            ("0x_", None),
            ("<<", None),
            ("!!int 9000", Some((true, Some(9000), "9000"))),
            ("!!int '9_000'", Some((true, Some(9000), "9000"))),
            ("!!int '010'", Some((true, Some(8), "8"))),
            ("!!int 0x1F", Some((true, Some(31), "31"))),
            ("!!int '1:30'", Some((true, Some(90), "90"))),
            ("!!int many", None),
            ("!!int '08'", None),
            ("!!float 3", Some((true, Some(3), "3.0"))),
            ("!!float '1e3'", Some((true, Some(1000), "1000.0"))),
            ("!!float '1:30'", Some((true, Some(90), "90.0"))),
            ("!!float .inf", Some((true, None, "inf"))),
            ("!!bool yes", Some((true, Some(1), "True"))),
            ("!!bool 'off'", Some((false, Some(0), "False"))),
            ("!!bool 1", None),
            ("!!str 9000", Some((true, Some(9000), "9000"))),
            ("!!str no", Some((true, None, "no"))),
            ("!!null x", Some((false, None, "None"))),
            ("! 12", Some((true, Some(12), "12"))),
            ("! '12'", Some((true, Some(12), "12"))),
        ];
        let mut wrong = Vec::new();
        for (text, expected) in cases {
            let document = yaml::load_config(&format!("port: {text}"));
            let found = document.as_ref().map(|document| {
                let value = &document["port"];
                (
                    truthy(value),
                    port_or(Some(document), 8787),
                    python_str(value).expect("a scalar"),
                )
            });
            let expected = expected.map(|(flag, port, shown)| (flag, port, shown.to_owned()));
            if found != expected {
                wrong.push(format!("{text:?}: {found:?}, not {expected:?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn null_config_values_keep_their_editor_defaults_instead_of_becoming_none() {
        let root = PathBuf::from("synthetic-vault");
        let config = parse_config(
            "viewer:\n  host:\n  tls_certfile:\n  tls_keyfile:\ngmail:\n  credentials_file:\n  token_file:\n",
            None,
            &root,
        )
        .expect("parse settings with empty YAML scalar values");

        assert_eq!(config.host, "None");
        assert_eq!(config.tls_certfile, "None");
        assert_eq!(config.tls_keyfile, "None");
        assert_eq!(config.gmail_credentials_file, "None");
        assert_eq!(config.gmail_token_file, "None");
        assert_eq!(
            config.null_text_fields,
            NullTextFields {
                host: true,
                tls_certfile: true,
                tls_keyfile: true,
                gmail_credentials_file: true,
                gmail_token_file: true,
            }
        );

        let draft = SettingsDraft::from_config(&config, &root);
        assert_eq!(draft.host, "127.0.0.1");
        assert!(draft.tls_certfile.is_empty());
        assert!(draft.tls_keyfile.is_empty());
        assert_eq!(
            draft.gmail_credentials_file,
            display(&root.join("config/google_oauth_client_secret.json"))
        );
        assert_eq!(
            draft.gmail_token_file,
            display(&root.join("config/gmail_token.json"))
        );

        let json = draft
            .to_json()
            .expect("serialize settings without turning empty values into paths");
        assert!(json.contains(r#""host":"127.0.0.1""#));
        assert!(json.contains(r#""tls_certfile":"""#));
        assert!(json.contains(r#""tls_keyfile":"""#));
        assert!(json.contains(r#""semantic_archive":{"text_index_enabled":false}"#));
        assert!(!json.contains(r#""credentials_file":"None""#));
        assert!(!json.contains(r#""token_file":"None""#));
    }

    #[test]
    fn text_search_setting_is_loaded_for_the_configuration_editor() {
        let root = PathBuf::from("synthetic-vault");
        let config = parse_config(
            "semantic_archive:\n  text_index_enabled: true\n  ocr_enabled: true\n",
            None,
            &root,
        )
        .expect("parse text indexing setting");

        assert!(config.text_index_enabled);
        let draft = SettingsDraft::from_config(&config, &root);
        assert!(draft.text_index_enabled);
        let json = draft.to_json().expect("serialize text indexing setting");
        assert!(json.contains(r#""semantic_archive":{"text_index_enabled":true}"#));
    }

    #[test]
    fn disabled_default_tasks_are_loaded_for_the_configuration_editor() {
        let root = std::env::temp_dir().join(format!(
            "lvault-settings-editor-tasks-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create synthetic vault");

        let config = read_settings(&root)
            .expect("read synthetic settings")
            .config
            .expect("read defaults");
        let tasks: Vec<_> = config.tasks.iter().map(|task| task.name.as_str()).collect();

        assert_eq!(
            tasks,
            [
                "Daily Backup",
                "Weekly Takeout Import",
                "Verify Weekly",
                "Weekly Restore Drill",
                "Legacy Bootable Disk Clone"
            ]
        );
        fs::remove_dir_all(root).expect("remove synthetic vault");
    }

    #[test]
    fn settings_draft_json_escapes_paths_and_requires_a_weekly_day() {
        let mut draft = SettingsDraft {
            host: "localhost".to_owned(),
            port: "9001".to_owned(),
            tls_enabled: true,
            allow_lan: false,
            tls_certfile: r#"C:\tls\cert".pem"#.to_owned(),
            tls_keyfile: "C:\\tls\\key.pem".to_owned(),
            gmail_api_enabled: true,
            gmail_credentials_file: "C:\\vault\\credentials.json".to_owned(),
            gmail_token_file: "C:\\vault\\token.json".to_owned(),
            source_sync_enabled: true,
            text_index_enabled: false,
            sources: vec!["C:\\Takeout".to_owned()],
            more_sources: 0,
            tasks: vec![TaskDraft {
                key: "weekly_takeout".to_owned(),
                enabled: true,
                name: "Weekly Takeout".to_owned(),
                frequency: "weekly".to_owned(),
                time: "03:00".to_owned(),
                days_text: "Sunday".to_owned(),
            }],
            more_tasks: 0,
        };

        let json = draft.to_json().expect("serialize valid settings");
        assert!(json.contains(r#""tls_certfile":"C:\\tls\\cert\".pem""#));
        assert!(json.contains(r#""google_takeout_sources":["C:\\Takeout"]"#));
        assert!(json.contains(r#""semantic_archive":{"text_index_enabled":false}"#));
        draft.tasks[0].days_text = "Sunday, Monday".to_owned();
        let json = draft.to_json().expect("serialize multiple weekly days");
        assert!(json.contains(r#""days":["Sunday","Monday"]"#));
        assert!(json.ends_with("]}}"));

        draft.tasks[0].days_text.clear();
        assert!(draft.to_json().is_err());
    }

    #[test]
    fn takeout_moves_sources_follows_python_truth_of_never_delete_sources() {
        let root =
            std::env::temp_dir().join(format!("lvault-settings-move-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("config")).expect("create synthetic config folder");
        let config = root.join("config/config.yaml");
        assert!(!takeout_moves_sources(&root));

        let cases = [
            ("safety:\n  never_delete_sources: true\n", false),
            ("safety:\n  never_delete_sources: false\n", true),
            ("safety: {}\n", false),
            ("safety:\n  never_delete_sources: 'false'\n", false),
            ("safety:\n  never_delete_sources: 0\n", true),
            ("safety:\n  never_delete_sources: ''\n", true),
        ];
        for (text, moves) in cases {
            fs::write(&config, text).expect("write synthetic config");
            assert_eq!(takeout_moves_sources(&root), moves, "{text}");
        }
        let _ = fs::remove_dir_all(&root);
    }
}
