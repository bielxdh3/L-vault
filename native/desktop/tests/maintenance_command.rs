use std::collections::HashSet;

use lvault_desktop::maintenance::TASKS;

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
