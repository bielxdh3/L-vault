from datetime import datetime, timedelta, timezone

import pytest
from localvault.backup_score import BackupCopy, RestoreEvidence, evaluate_backup_score


def test_same_failure_domain_counts_once_and_independent_offsite_copy_improves_topology():
    as_of = datetime(2026, 12, 1, tzinfo=timezone.utc)
    copies = (
        BackupCopy("primary", "desktop-disk", "disk", False, False, as_of, True, True),
        BackupCopy("duplicate", "desktop-disk", "disk", False, False, as_of, True, True),
    )
    restore = RestoreEvidence("passed", as_of)

    same_domain = evaluate_backup_score(copies, restore, as_of=as_of)
    with_offsite = evaluate_backup_score(
        copies + (BackupCopy("offsite", "cloud-account", "object-storage", True, True, as_of, True, True),),
        restore,
        as_of=as_of,
    )

    assert same_domain.independent_copy_count == 1
    assert with_offsite.independent_copy_count == 2
    assert same_domain.topology.score < with_offsite.topology.score


def test_old_unreachable_duplicates_are_explained_once_per_failure_domain():
    as_of = datetime(2026, 12, 1, tzinfo=timezone.utc)
    copies = (
        BackupCopy("old", "disk-a", "disk", False, False, as_of - timedelta(days=31), False, False),
        BackupCopy("old-duplicate", " DISK-A ", "disk", False, False, as_of - timedelta(days=45), False, False),
        BackupCopy("unknown", "cloud-b", "object-storage", True, True, None, None, None),
    )

    result = evaluate_backup_score(copies, as_of=as_of)
    deductions = {item.factor: item for item in result.deductions}

    assert result.independent_copy_count == 2
    assert result.backup_evidence.score == 0
    assert "Only 0 of 3 target independent domains" in deductions["freshness"].reason
    assert "1 are stale" in deductions["freshness"].reason
    assert "1 are unknown" in deductions["freshness"].reason
    assert "Only 0 of 3 target independent domains" in deductions["reachability"].reason
    assert "1 are unreachable" in deductions["reachability"].reason
    assert "1 are unknown" in deductions["reachability"].reason
    assert "Only 0 of 3 target independent domains" in deductions["integrity_verification"].reason
    assert "1 are unverified" in deductions["integrity_verification"].reason
    assert "1 are unknown" in deductions["integrity_verification"].reason
    assert "within 30 days" in deductions["freshness"].action
    assert "successful reachability check" in deductions["reachability"].action
    assert "integrity verification" in deductions["integrity_verification"].action
    assert all(deductions[factor].action for factor in ("freshness", "reachability", "integrity_verification"))


def test_one_good_copy_supplies_evidence_for_its_shared_failure_domain():
    as_of = datetime(2026, 12, 1, tzinfo=timezone.utc)
    copies = (
        BackupCopy("old-unavailable", "disk-a", "disk", False, False, as_of - timedelta(days=31), False, False),
        BackupCopy("current-available", " DISK-A ", "disk", False, False, as_of, True, True),
    )

    result = evaluate_backup_score(copies, as_of=as_of)
    deductions = {item.factor: item for item in result.deductions}

    assert result.independent_copy_count == 1
    assert result.backup_evidence.score == 7
    assert "Only 1 of 3 target independent domains" in deductions["freshness"].reason
    assert "0 are stale and 0 are unknown" in deductions["freshness"].reason
    assert "Only 1 of 3 target independent domains" in deductions["reachability"].reason
    assert "0 are unreachable and 0 are unknown" in deductions["reachability"].reason
    assert "Only 1 of 3 target independent domains" in deductions["integrity_verification"].reason
    assert "0 are unverified and 0 are unknown" in deductions["integrity_verification"].reason


def test_reachability_action_targets_an_unknown_domain_not_a_duplicate_in_a_reachable_domain():
    as_of = datetime(2026, 12, 1, tzinfo=timezone.utc)
    copies = (
        BackupCopy("reachable", "disk-a", "disk", False, False, as_of, True, True),
        BackupCopy("unreachable-duplicate", " DISK-A ", "disk", False, False, as_of, False, False),
        BackupCopy("reachable", "cloud-b", "object-storage", True, True, as_of, True, True),
        BackupCopy("unknown", "offsite-c", "object-storage", True, True, None, None, None),
    )

    result = evaluate_backup_score(copies, as_of=as_of)
    deduction = next(item for item in result.deductions if item.factor == "reachability")

    assert result.independent_copy_count == 3
    assert result.backup_evidence.score == 13
    assert "Only 2 of 3 target independent domains are reachable" in deduction.reason
    assert "0 are unreachable and 1 are unknown" in deduction.reason
    assert "unknown independent failure domain" in deduction.action.lower()
    assert "reconnect" not in deduction.action.lower()


def test_stale_unreachable_unverified_and_missing_evidence_are_deducted():
    as_of = datetime(2026, 12, 1, tzinfo=timezone.utc)
    copies = (
        BackupCopy("stale", "disk-a", "disk", False, False, as_of - timedelta(days=31), False, False),
        BackupCopy("unknown", "cloud-a", "object-storage", True, True, None, None, None),
    )

    result = evaluate_backup_score(copies, RestoreEvidence(), as_of=as_of)
    deductions = {item.factor: item for item in result.deductions}

    for factor in ("freshness", "reachability", "integrity_verification", "restore_status", "restore_freshness"):
        assert factor in deductions
        assert deductions[factor].points > 0
        assert deductions[factor].reason
        assert deductions[factor].action
    assert "stale" in deductions["freshness"].reason.lower()
    assert "unknown" in deductions["freshness"].reason.lower()
    assert "unknown" in deductions["reachability"].reason.lower()
    assert "unreachable" in deductions["reachability"].reason.lower()
    assert "unverified" in deductions["integrity_verification"].reason.lower()
    assert "unknown" in deductions["integrity_verification"].reason.lower()
    assert "unknown" in deductions["restore_status"].reason.lower()
    assert "unknown" in deductions["restore_freshness"].reason.lower()
    assert all(item.reason and item.action for item in result.deductions)


def test_missing_media_type_is_named_in_its_deduction():
    as_of = datetime(2026, 12, 1, tzinfo=timezone.utc)
    copies = (
        BackupCopy("known", "disk-a", "disk"),
        BackupCopy("unknown", "cloud-a"),
    )

    result = evaluate_backup_score(copies, as_of=as_of)
    deduction = next(item for item in result.deductions if item.factor == "media_diversity")

    assert "missing" in deduction.reason.lower()
    assert deduction.action


def test_timezone_naive_as_of_is_rejected():
    with pytest.raises(ValueError, match="timezone-aware"):
        evaluate_backup_score((), RestoreEvidence(), as_of=datetime(2026, 12, 1))


def test_timezone_naive_evidence_timestamps_are_rejected():
    as_of = datetime(2026, 12, 1, tzinfo=timezone.utc)
    copy = BackupCopy("copy", last_backup_at=datetime(2026, 11, 1))

    with pytest.raises(ValueError, match="timezone-aware"):
        evaluate_backup_score((copy,), RestoreEvidence(), as_of=as_of)
    with pytest.raises(ValueError, match="timezone-aware"):
        evaluate_backup_score((), RestoreEvidence("passed", datetime(2026, 11, 1)), as_of=as_of)


def test_restore_status_and_freshness_are_separate_and_limit_total_score():
    as_of = datetime(2026, 12, 1, tzinfo=timezone.utc)
    copies = (
        BackupCopy("primary", "disk-a", "disk", False, False, as_of, True, True),
        BackupCopy("local-copy", "disk-b", "disk", True, False, as_of, True, True),
        BackupCopy("offsite-copy", "cloud-a", "object-storage", True, True, as_of, True, True),
    )

    passed = evaluate_backup_score(copies, RestoreEvidence("passed", as_of), as_of=as_of)
    failed = evaluate_backup_score(copies, RestoreEvidence("failed", as_of), as_of=as_of)
    stale = evaluate_backup_score(copies, RestoreEvidence("passed", as_of - timedelta(days=91)), as_of=as_of)
    missing = evaluate_backup_score(copies, None, as_of=as_of)

    assert passed.score == 100
    assert failed.topology == passed.topology
    assert failed.backup_evidence == passed.backup_evidence
    assert failed.restore_evidence.score == 25
    assert failed.score <= 75
    assert stale.restore_evidence.score == 25
    assert stale.score <= 75
    assert missing.restore_evidence.score == 0
    assert missing.score <= 50


def test_evaluation_is_deterministic_and_preserves_raw_inputs():
    as_of = datetime(2026, 12, 1, tzinfo=timezone.utc)
    copy = BackupCopy("primary", " Cloud-A ", "Object Storage", True, True, as_of, True, True)
    copies = (copy,)
    restore = RestoreEvidence("passed", as_of)

    first = evaluate_backup_score(copies, restore, as_of=as_of)
    second = evaluate_backup_score(copies, restore, as_of=as_of)

    assert first == second
    assert first.copies == copies
    assert first.restore == restore
    assert first.as_of == as_of
    assert first.score <= 100
    assert first.score == 100 - sum(item.points for item in first.deductions)
