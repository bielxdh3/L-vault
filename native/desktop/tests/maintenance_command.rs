use std::collections::HashSet;

use lvault_desktop::maintenance::{
    DELETE_EMAIL, TASKS, delete_arguments, verify_arguments, verify_summary,
};

#[test]
fn only_the_scheduled_task_changes_skip_the_script_prompt() {
    let confirmed: Vec<&str> = TASKS
        .iter()
        .filter(|task| task.flags == ["--yes"])
        .map(|task| task.command)
        .collect();

    assert_eq!(confirmed, ["schedule-install", "schedule-remove"]);
}

#[test]
fn inbox_import_is_the_web_ingest_all_routine_under_sources() {
    let task = TASKS
        .iter()
        .find(|task| task.label == "Importar inbox")
        .expect("inbox import routine");

    assert_eq!(task.command, "ingest-all");
    assert_eq!(task.group, "Fontes e importação");
    assert!(task.flags.is_empty());
    assert!(!task.rootless);
}

#[test]
fn every_routine_can_be_told_apart_and_each_group_is_listed_once() {
    let labels: HashSet<&str> = TASKS.iter().map(|task| task.label).collect();
    assert_eq!(labels.len(), TASKS.len());

    let mut groups: Vec<&str> = TASKS.iter().map(|task| task.group).collect();
    groups.dedup();
    let distinct: HashSet<&str> = groups.iter().copied().collect();
    assert_eq!(groups.len(), distinct.len());
}

#[test]
fn only_the_synthetic_drill_is_started_without_a_vault_argument() {
    let rootless: Vec<&str> = TASKS
        .iter()
        .filter(|task| task.rootless)
        .map(|task| task.command)
        .collect();

    assert_eq!(rootless, ["recovery-test"]);
}

#[test]
fn gmail_upkeep_commands_are_listed_under_their_group() {
    let gmail: Vec<&str> = TASKS
        .iter()
        .filter(|task| task.group == "Gmail")
        .map(|task| task.command)
        .collect();

    assert_eq!(
        gmail,
        [
            "gmail-dedupe-audit",
            "rename-gmail-files",
            "gmail-repair-runs"
        ]
    );
}

#[test]
fn email_deletion_reuses_delete_file_without_the_interactive_prompt() {
    assert_eq!(DELETE_EMAIL.command, "delete-file");
    assert_eq!(DELETE_EMAIL.flags, ["--yes"]);
}

#[test]
fn a_stored_path_is_never_read_as_an_option() {
    assert_eq!(delete_arguments("-x.eml"), ["--", "-x.eml"]);
}

#[test]
fn a_manifest_check_takes_a_run_number_and_an_optional_digest() {
    let digest = "a".repeat(64);
    assert_eq!(verify_arguments(" 7 ", "").expect("run"), ["7"]);
    assert_eq!(
        verify_arguments("7", &digest).expect("pinned run"),
        ["--sha256", digest.as_str(), "7"]
    );
    for (run, sha256) in [("", ""), ("0", ""), ("-1", ""), ("7", "abc")] {
        assert!(verify_arguments(run, sha256).is_err(), "{run} {sha256}");
    }
}

#[test]
fn a_manifest_answer_is_told_in_words() {
    let ok = r#"{"mismatches":[],"objects":3,"run_id":7,"sha256":"ab","status":"ok"}"#;
    assert_eq!(
        verify_summary(ok).expect("sealed run"),
        "Manifesto conferido: 3 arquivo(s), todos iguais.\nSHA-256 do manifesto: ab"
    );

    let failed = r#"{"mismatches":[{"id":5,"reason":"missing"}],"objects":3,"sha256":"ab","status":"failed"}"#;
    assert!(
        verify_summary(failed)
            .expect("mismatch")
            .starts_with("1 de 3 arquivo(s) não conferem.\nItem 5: missing")
    );

    let unsealed = r#"{"error":"manifest_not_found","run_id":7,"status":"failed"}"#;
    assert_eq!(
        verify_summary(unsealed).expect("unsealed run"),
        "Este backup não tem manifesto registrado."
    );
    assert_eq!(verify_summary("Traceback"), None);
}
