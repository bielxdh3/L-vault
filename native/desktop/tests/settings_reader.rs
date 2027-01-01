use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lvault_desktop::dashboard::DashboardError;
use lvault_desktop::settings::{FolderState, SOURCE_LIMIT, TASK_LIMIT, TEXT_LIMIT, read_settings};

static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let id = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("lvault-settings-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&root).expect("create disposable test root");
        Self(root)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().expect("synthetic file parent"))
            .expect("create synthetic file directory");
        std::fs::write(path, contents).expect("write synthetic file");
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_vault_without_configuration_shows_the_defaults() {
    let root = TestRoot::new();

    let settings = read_settings(root.path()).expect("read settings");

    assert_eq!(settings.password_configured, Some(false));
    assert_eq!(settings.inbox.state, FolderState::Missing);
    let config = settings.config.expect("defaults");
    assert_eq!((config.host.as_str(), config.port), ("127.0.0.1", 8787));
    assert!(!config.tls_enabled && !config.allow_lan && !config.gmail_api_enabled);
    assert!(!config.text_index_enabled);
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
}

#[test]
fn configured_values_replace_the_defaults() {
    let root = TestRoot::new();
    root.write("inbox/google_takeout/a.zip", "synthetic");
    let present = root.path().join("inbox");
    let absent = root.path().join("absent");
    root.write(
        "config/config.yaml",
        &format!(
            "viewer: {{host: 0.0.0.0, port: 9000, tls_enabled: yes, allow_lan: true}}\n\
             gmail: {{api_enabled: true}}\n\
             source_sync:\n  google_takeout_sources:\n    - '{}'\n    - '{}'\n    \
             - '\\\\server.invalid\\share'\n    - relative\n\
             semantic_archive: {{text_index_enabled: true}}\n\
             automation:\n  tasks:\n    daily_backup: {{enabled: false}}\n    \
             verify_weekly: {{time: '06:30'}}\n    extra: {{}}\n",
            present.display(),
            absent.display()
        ),
    );

    let settings = read_settings(root.path()).expect("read settings");

    assert_eq!(settings.inbox.state, FolderState::Found);
    let config = settings.config.expect("readable configuration");
    assert_eq!((config.host.as_str(), config.port), ("0.0.0.0", 9000));
    assert!(config.tls_enabled && config.allow_lan && config.gmail_api_enabled);
    assert!(config.text_index_enabled);
    let states: Vec<_> = config.sources.iter().map(|source| source.state).collect();
    assert_eq!(
        states,
        [
            FolderState::Found,
            FolderState::Missing,
            FolderState::NotChecked,
            FolderState::NotChecked
        ]
    );
    let tasks: Vec<_> = config
        .tasks
        .iter()
        .map(|task| format!("{} {} {}", task.name, task.frequency, task.time))
        .collect();
    assert_eq!(
        tasks,
        [
            "Daily Backup daily 02:00",
            "Weekly Takeout Import weekly 03:00",
            "Verify Weekly weekly 06:30",
            "Weekly Restore Drill weekly 05:00",
            "Legacy Bootable Disk Clone daily 03:00",
            "extra daily 03:00"
        ]
    );
}

#[test]
fn a_configuration_that_cannot_be_understood_is_not_replaced_by_defaults() {
    for text in [
        "viewer: [",
        "viewer:\n",
        "viewer: {port: many}",
        "base: &base {host: 0.0.0.0}\nviewer: {<<: *base}",
        &"#".repeat(1_100_000),
    ] {
        let root = TestRoot::new();
        root.write("config/config.yaml", text);

        let settings = read_settings(root.path()).expect("read settings");

        assert!(settings.config.is_none(), "{:.40}", text);
    }
}

#[test]
fn only_the_presence_of_the_password_is_reported() {
    let root = TestRoot::new();
    root.write(
        "config/auth.json",
        r#"{"salt": "s", "password_hash": "synthetic-hash", "session_secret": "synthetic-secret",
            "session_version": "v"}"#,
    );

    let settings = read_settings(root.path()).expect("read settings");

    assert_eq!(settings.password_configured, Some(true));
    assert!(!format!("{settings:?}").contains("synthetic-"));

    root.write("config/auth.json", r#"{"salt": "s"}"#);
    let settings = read_settings(root.path()).expect("read settings");
    assert_eq!(settings.password_configured, Some(false));
}

#[cfg(windows)]
fn junction(link: &Path, target: &Path) {
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("run mklink");
    assert!(made.status.success(), "create junction: {made:?}");
}

#[cfg(windows)]
#[test]
fn links_are_never_followed() {
    let outside = TestRoot::new();
    outside.write("config.yaml", "viewer: {host: from-outside}");
    outside.write("auth.json", "{}");
    let root = TestRoot::new();
    junction(&root.path().join("config"), outside.path());
    std::fs::create_dir(root.path().join("inbox")).expect("create inbox");
    // `mklink` reads a forward slash as a switch.
    let takeout = root.path().join("inbox").join("google_takeout");
    junction(&takeout, outside.path());

    let settings = read_settings(root.path()).expect("read settings");

    assert_eq!(settings.password_configured, None);
    assert!(settings.config.is_none());
    assert_eq!(settings.inbox.state, FolderState::NotChecked);
}

#[test]
fn the_password_record_must_be_the_json_the_web_panel_loads() {
    let record = r#"{"salt": "s", "password_hash": "h", "session_secret": "x",
        "session_version": null}"#;
    for (text, configured) in [
        (record.to_owned(), true),
        // Each of these is valid YAML with the four keys.
        (
            "salt: s\npassword_hash: h\nsession_secret: x\nsession_version: v\n".to_owned(),
            false,
        ),
        (
            "{salt: s, password_hash: h, session_secret: x, session_version: v}".to_owned(),
            false,
        ),
        (format!("\u{feff}{record}"), false),
        (format!("{record}\n---\n"), false),
        (format!("[{record}]"), false),
    ] {
        let root = TestRoot::new();
        root.write("config/auth.json", &text);

        let settings = read_settings(root.path()).expect("read settings");

        assert_eq!(settings.password_configured, Some(configured), "{text}");
    }
}

#[test]
fn values_are_converted_as_the_web_page_converts_them() {
    let root = TestRoot::new();
    root.write(
        "config/config.yaml",
        "viewer: {host: , port: 9000.9, tls_enabled: 'no', allow_lan: 0}\n\
         gmail: {api_enabled: }\n\
         source_sync: {google_takeout_sources: [5]}\n\
         automation: {tasks: {daily_backup: {time: 12:30, name: True}}}\n",
    );

    let config = read_settings(root.path())
        .expect("read settings")
        .config
        .expect("readable configuration");

    assert_eq!((config.host.as_str(), config.port), ("None", 9000));
    assert!(config.tls_enabled && !config.allow_lan && !config.gmail_api_enabled);
    assert_eq!(config.sources[0].path, "5");
    assert_eq!(
        (config.tasks[0].name.as_str(), config.tasks[0].time.as_str()),
        ("True", "750")
    );

    for empty in ["false", "[]", "0", "''", "{}"] {
        root.write("config/config.yaml", empty);
        let settings = read_settings(root.path()).expect("read settings");
        assert_eq!(settings.config.expect("defaults").port, 8787, "{empty}");
    }
}

fn config_of(text: &str) -> lvault_desktop::settings::ConfigData {
    let root = TestRoot::new();
    root.write("config/config.yaml", text);
    read_settings(root.path())
        .expect("read settings")
        .config
        .unwrap_or_else(|| panic!("unreadable: {:.200}", text))
}

#[test]
fn disabled_tasks_remain_available_for_editing_even_with_non_text_fields() {
    let config = config_of(
        "automation:\n  tasks:\n    daily_backup: {enabled: false, name: [a], time: {b: 1}}\n    \
         off: {enabled: no, frequency: []}\n",
    );

    let names: Vec<_> = config.tasks.iter().map(|task| task.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "(valor não textual)",
            "Weekly Takeout Import",
            "Verify Weekly",
            "Weekly Restore Drill",
            "Legacy Bootable Disk Clone",
            "False",
        ]
    );
    assert!(!config.tasks[0].enabled);
    assert_eq!(config.tasks[0].time, "(valor não textual)");
    assert!(!config.tasks[5].enabled);
    assert_eq!(config.tasks[5].frequency, "(valor não textual)");
}

#[test]
fn a_value_that_is_only_shown_never_refuses_the_configuration() {
    let long = "x".repeat(TEXT_LIMIT + 10);
    let config = config_of(&format!(
        "viewer: {{host: [a]}}\n\
         source_sync: {{google_takeout_sources: [{{a: 1}}, '{long}']}}\n\
         automation: {{tasks: {{daily_backup: {{name: '{long}', time: []}}}}}}\n"
    ));

    let cut = format!("{}…", "x".repeat(TEXT_LIMIT));
    assert_eq!(config.host, "(valor não textual)");
    assert_eq!(config.sources[0].state, FolderState::NotChecked);
    assert_eq!(config.sources[1].path, cut);
    assert_eq!(config.sources[1].state, FolderState::NotChecked);
    assert_eq!(config.tasks[0].name, cut);
    assert_eq!(config.tasks[0].time, "(valor não textual)");
}

#[test]
fn a_file_full_of_tasks_is_read_in_one_pass() {
    // Close to the size limit: searching every task among the earlier ones would take minutes.
    let mut text = "automation:\n  tasks:\n".to_owned();
    let count = 60_000;
    for index in 0..count {
        text.push_str(&format!("    t{index}: {{}}\n"));
    }
    assert!(text.len() < 1_048_576);
    let started = std::time::Instant::now();

    let config = config_of(&text);

    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    assert_eq!(config.tasks.len(), TASK_LIMIT);
    // All five defaults remain available for editing alongside configured tasks.
    assert_eq!(config.more_tasks, count + 5 - TASK_LIMIT);
    assert_eq!(config.tasks[5].name, "t0");
}

#[test]
fn only_the_first_takeout_sources_are_looked_up() {
    let root = TestRoot::new();
    let sources: Vec<_> = (0..5000).map(|index| format!("s{index}")).collect();
    root.write(
        "config/config.yaml",
        &format!(
            "source_sync: {{google_takeout_sources: [{}]}}",
            sources.join(", ")
        ),
    );

    let config = read_settings(root.path())
        .expect("read settings")
        .config
        .expect("readable configuration");

    assert_eq!(config.sources.len(), SOURCE_LIMIT);
    assert_eq!(config.more_sources, 5000 - SOURCE_LIMIT);
}

#[test]
fn files_built_to_exhaust_the_parser_are_refused() {
    let root = TestRoot::new();
    root.write("config/config.yaml", &"[".repeat(500_000));
    root.write("config/auth.json", &"{\"a\":".repeat(100_000));

    let settings = read_settings(root.path()).expect("read settings");

    assert!(settings.config.is_none());
    assert_eq!(settings.password_configured, Some(false));
}

#[test]
fn a_missing_vault_is_an_error() {
    let root = TestRoot::new();

    assert_eq!(
        read_settings(&root.path().join("absent")),
        Err(DashboardError::RootUnavailable)
    );
}
