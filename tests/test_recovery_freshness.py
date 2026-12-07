import json
from datetime import datetime, timedelta, timezone

import pytest

from localvault import db
from localvault.config import ensure_directories
from localvault.health import health_snapshot
from localvault.recovery_freshness import recovery_freshness_snapshot


def test_daily_backup_success_without_capture_manifest_is_missing_and_not_healthy(tmp_path, monkeypatch):
    p = _prepared_health(tmp_path, monkeypatch)
    now = datetime.now(timezone.utc).isoformat()
    _insert_run(p, "localvault", "daily_backup", "ok", now)

    health = health_snapshot(p)
    recovery = health["metrics"].get("recovery_freshness", {})
    backup = recovery.get("sources", {}).get("daily_backup", {})

    assert backup.get("status") == "missing"
    assert backup.get("evidence_source") == "backup_runs + backup_manifests.run_id"
    assert recovery.get("healthy") is False
    assert health["status"] == "attention"


def test_daily_backup_requires_manifest_for_the_same_run(tmp_path, monkeypatch):
    p = _prepared_health(tmp_path, monkeypatch)
    now = datetime.now(timezone.utc).isoformat()
    earlier_run = _insert_run(p, "localvault", "daily_backup", "ok", now)
    latest_run = _insert_run(p, "localvault", "daily_backup", "ok", now)
    _create_manifest_table(p)
    _insert_manifest(p, earlier_run)

    result = health_snapshot(p)["metrics"]["recovery_freshness"]["sources"]["daily_backup"]

    assert latest_run != earlier_run
    assert result["status"] == "missing"
    assert result["reason"] == "capture_manifest_missing"


@pytest.mark.parametrize(("age_days", "expected"), [(29, "current"), (31, "stale")])
def test_daily_backup_manifest_uses_30_day_freshness_window(tmp_path, monkeypatch, age_days, expected):
    p = _prepared_health(tmp_path, monkeypatch)
    finished = (datetime.now(timezone.utc) - timedelta(days=age_days)).isoformat()
    run_id = _insert_run(p, "localvault", "daily_backup", "ok", finished)
    _create_manifest_table(p)
    _insert_manifest(p, run_id)

    result = health_snapshot(p)["metrics"]["recovery_freshness"]["sources"]["daily_backup"]

    assert result["status"] == expected
    assert result["max_age_days"] == 30
    assert result["evidence_source"] == "backup_runs + backup_manifests.run_id"


@pytest.mark.parametrize("run_status", ["warning", "failed"])
def test_non_successful_daily_backup_is_failed_evidence(tmp_path, monkeypatch, run_status):
    p = _prepared_health(tmp_path, monkeypatch)
    now = datetime.now(timezone.utc).isoformat()
    run_id = _insert_run(p, "localvault", "daily_backup", run_status, now)
    _create_manifest_table(p)
    _insert_manifest(p, run_id)

    result = health_snapshot(p)["metrics"]["recovery_freshness"]["sources"]["daily_backup"]

    assert result["status"] == "failed"
    assert result["reason"] == "backup_run_failed"


def test_in_progress_backup_is_unknown_evidence(tmp_path, monkeypatch):
    p = _prepared_health(tmp_path, monkeypatch)
    now = datetime.now(timezone.utc).isoformat()
    _insert_run(p, "localvault", "daily_backup", "running", now)

    result = health_snapshot(p)["metrics"]["recovery_freshness"]["sources"]["daily_backup"]

    assert result["status"] == "unknown"
    assert result["reason"] == "backup_run_incomplete"


@pytest.mark.parametrize("finished_at", [None, "2026-12-01T12:00:00", "not-a-timestamp"])
def test_daily_backup_timestamp_must_be_present_and_timezone_aware(tmp_path, monkeypatch, finished_at):
    p = _prepared_health(tmp_path, monkeypatch)
    run_id = _insert_run(p, "localvault", "daily_backup", "ok", finished_at)
    _create_manifest_table(p)
    _insert_manifest(p, run_id)

    result = health_snapshot(p)["metrics"]["recovery_freshness"]["sources"]["daily_backup"]

    assert result["status"] == "unknown"
    assert result["timestamp"] is None
    assert result["reason"] == "timestamp_missing_or_invalid"


def test_future_daily_backup_timestamp_is_failed_evidence(tmp_path, monkeypatch):
    p = _prepared_health(tmp_path, monkeypatch)
    future = (datetime.now(timezone.utc) + timedelta(days=1)).isoformat()
    run_id = _insert_run(p, "localvault", "daily_backup", "ok", future)
    _create_manifest_table(p)
    _insert_manifest(p, run_id)

    result = health_snapshot(p)["metrics"]["recovery_freshness"]["sources"]["daily_backup"]

    assert result["status"] == "failed"
    assert result["reason"] == "timestamp_in_future"


def test_verification_replica_and_restore_evidence_remain_distinct():
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    result = recovery_freshness_snapshot(
        daily_backup=None,
        daily_backup_capture="missing",
        full_verification={"run_id": 12, "status": "ok", "finished_at": (now - timedelta(days=1)).isoformat()},
        replica={"status": "completed"},
        now=now,
    )

    assert result["sources"]["full_verification"]["status"] == "current"
    assert result["sources"]["full_verification"]["evidence_source"] == "backup_runs[source=vault,mode=verify_full]"
    assert result["sources"]["replica"]["status"] == "unknown"
    assert result["sources"]["replica"]["reason"] == "replica_timestamp_missing"
    assert result["sources"]["restore_drill"]["status"] == "missing"
    assert result["sources"]["restore_drill"]["max_age_days"] == 90
    assert result["healthy"] is False


@pytest.mark.parametrize(("age_days", "expected"), [(89, "current"), (91, "stale")])
def test_restore_evidence_uses_separate_90_day_window(age_days, expected):
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    result = recovery_freshness_snapshot(
        daily_backup=None,
        daily_backup_capture="missing",
        full_verification=None,
        replica=None,
        restore_drill={"status": "passed", "finished_at": (now - timedelta(days=age_days)).isoformat(), "synthetic": False},
        now=now,
    )

    assert result["sources"]["restore_drill"]["status"] == expected
    assert result["sources"]["restore_drill"]["max_age_days"] == 90


def test_recent_synthetic_restore_drill_does_not_prove_real_recovery():
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    result = recovery_freshness_snapshot(
        daily_backup={"run_id": 1, "status": "ok", "finished_at": now.isoformat()},
        daily_backup_capture="present",
        full_verification={"run_id": 2, "status": "ok", "finished_at": now.isoformat()},
        replica={"status": "completed", "finished_at": now.isoformat()},
        restore_drill={"status": "passed", "finished_at": now.isoformat(), "synthetic": True},
        now=now,
    )

    restore = result["sources"]["restore_drill"]
    assert restore["status"] == "unknown"
    assert restore["reason"] == "synthetic_restore_evidence_not_real"
    assert restore["timestamp"] == now.isoformat()
    assert restore["evidence_source"] == "synthetic recovery-test output"
    assert restore["evidence"]["evidence_type"] == "synthetic"
    assert restore["evidence"]["real_restore_points_available"] is False
    assert result["healthy"] is False


def test_nested_synthetic_recovery_fixture_does_not_prove_real_recovery():
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    result = recovery_freshness_snapshot(
        daily_backup=None,
        daily_backup_capture="missing",
        full_verification=None,
        replica=None,
        restore_drill={
            "status": "passed",
            "finished_at": now.isoformat(),
            "fixture": {"synthetic": True, "temporary": True, "bounded": True},
        },
        now=now,
    )

    restore = result["sources"]["restore_drill"]
    assert restore["status"] == "unknown"
    assert restore["reason"] == "synthetic_restore_evidence_not_real"
    assert restore["evidence_source"] == "synthetic recovery-test output"
    assert restore["evidence"]["evidence_type"] == "synthetic"
    assert result["healthy"] is False


def test_pr34_nested_synthetic_output_preserves_provenance_and_stays_unknown():
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    fixture = {"synthetic": True, "temporary": True, "bounded": True, "real_backup": False}
    source_evidence = {"format": "returned_json", "synthetic": True, "persisted": False}
    result = recovery_freshness_snapshot(
        daily_backup={"run_id": 1, "status": "ok", "finished_at": now.isoformat()},
        daily_backup_capture="present",
        full_verification={"run_id": 2, "status": "ok", "finished_at": now.isoformat()},
        replica={"status": "completed", "finished_at": now.isoformat()},
        restore_drill={
            "schema": 2,
            "status": "passed",
            "started_at_utc": now.isoformat(),
            "finished_at_utc": now.isoformat(),
            "fixture": fixture,
            "evidence": source_evidence,
        },
        now=now,
    )

    restore = result["sources"]["restore_drill"]
    assert restore["status"] == "unknown"
    assert restore["reason"] == "synthetic_restore_evidence_not_real"
    assert restore["timestamp"] == now.isoformat()
    assert restore["evidence_source"] == "synthetic recovery-test output"
    assert restore["evidence"]["synthetic"] is True
    assert restore["evidence"]["persisted"] is False
    assert restore["evidence"]["fixture"] == fixture
    assert restore["evidence"]["source_evidence"] == source_evidence
    assert result["healthy"] is False


@pytest.mark.parametrize(
    ("fixture", "source_evidence"),
    [
        ({"synthetic": True}, {"synthetic": False, "persisted": True}),
        ({"synthetic": False}, {"synthetic": True, "persisted": True}),
        ({"synthetic": False}, {"synthetic": False, "persisted": False}),
    ],
)
def test_any_nested_synthetic_or_non_persisted_flag_excludes_real_freshness(fixture, source_evidence):
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    result = recovery_freshness_snapshot(
        daily_backup=None,
        daily_backup_capture="missing",
        full_verification=None,
        replica=None,
        restore_drill={
            "status": "passed",
            "finished_at_utc": now.isoformat(),
            "fixture": fixture,
            "evidence": source_evidence,
        },
        now=now,
    )

    restore = result["sources"]["restore_drill"]
    assert restore["status"] == "unknown"
    assert restore["reason"] == "synthetic_restore_evidence_not_real"
    assert restore["evidence"]["synthetic"] is True
    assert restore["evidence"]["persisted"] is False
    assert result["healthy"] is False


def test_replica_v2_timestamp_without_manifest_verification_remains_unknown():
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    result = recovery_freshness_snapshot(
        daily_backup=None,
        daily_backup_capture="missing",
        full_verification=None,
        replica={
            "status": "completed",
            "schema_version": 2,
            "timestamp": now.isoformat(),
            "manifest_sha256": "a" * 64,
            "manifest": {"operation": {"completed_at": now.isoformat()}},
        },
        now=now,
    )

    replica = result["sources"]["replica"]
    assert replica["status"] == "unknown"
    assert replica["reason"] == "replica_manifest_verification_missing"
    assert result["healthy"] is False


def test_replica_v2_missing_verification_record_remains_missing():
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    digest = "a" * 64
    result = recovery_freshness_snapshot(
        daily_backup=None,
        daily_backup_capture="missing",
        full_verification=None,
        replica={
            "status": "completed",
            "schema_version": 2,
            "manifest_sha256": digest,
            "manifest": {"operation": {"completed_at": now.isoformat()}},
            "manifest_verification": {"status": "missing"},
        },
        now=now,
    )

    replica = result["sources"]["replica"]
    assert replica["status"] == "unknown"
    assert replica["reason"] == "replica_manifest_verification_missing"
    assert replica["evidence"]["manifest_sha256"] == digest
    assert result["healthy"] is False


def test_verified_replica_v2_freshness_requires_matching_manifest_digest():
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    digest = "a" * 64
    result = recovery_freshness_snapshot(
        daily_backup=None,
        daily_backup_capture="missing",
        full_verification=None,
        replica={
            "status": "completed",
            "schema_version": 2,
            "manifest_sha256": digest,
            "manifest": {"operation": {"completed_at": now.isoformat()}},
            "manifest_verification": {"status": "verified", "manifest_sha256": digest},
        },
        now=now,
    )

    replica = result["sources"]["replica"]
    assert replica["status"] == "current"
    assert replica["timestamp"] == now.isoformat()
    assert replica["evidence"]["manifest_verification"]["manifest_sha256"] == digest


def test_verified_replica_v2_requires_completion_time_from_manifest():
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    digest = "a" * 64
    result = recovery_freshness_snapshot(
        daily_backup=None,
        daily_backup_capture="missing",
        full_verification=None,
        replica={
            "status": "completed",
            "schema_version": 2,
            "manifest_sha256": digest,
            "timestamp": now.isoformat(),
            "manifest": {"operation": {}},
            "manifest_verification": {"status": "verified", "manifest_sha256": digest},
        },
        now=now,
    )

    replica = result["sources"]["replica"]
    assert replica["status"] == "unknown"
    assert replica["timestamp"] is None
    assert replica["reason"] == "replica_timestamp_missing"


@pytest.mark.parametrize(
    "verification",
    [
        {"status": "mismatch", "manifest_sha256": "a" * 64},
        {"status": "verified", "manifest_sha256": "b" * 64},
    ],
)
def test_replica_v2_invalid_or_unmatched_verification_stays_unknown(verification):
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    result = recovery_freshness_snapshot(
        daily_backup=None,
        daily_backup_capture="missing",
        full_verification=None,
        replica={
            "status": "completed",
            "schema_version": 2,
            "manifest_sha256": "a" * 64,
            "manifest": {"operation": {"completed_at": now.isoformat()}},
            "manifest_verification": verification,
        },
        now=now,
    )

    replica = result["sources"]["replica"]
    assert replica["status"] == "unknown"
    assert replica["reason"] == "replica_manifest_verification_invalid"
    assert result["healthy"] is False


def test_failed_source_evidence_never_produces_healthy_projection():
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    result = recovery_freshness_snapshot(
        daily_backup={"run_id": 1, "status": "warning", "finished_at": now.isoformat()},
        daily_backup_capture="present",
        full_verification={"run_id": 2, "status": "failed", "finished_at": now.isoformat()},
        replica={"status": "incomplete"},
        restore_drill={"status": "failed", "finished_at": now.isoformat()},
        now=now,
    )

    assert {name: source["status"] for name, source in result["sources"].items()} == {
        "daily_backup": "failed",
        "full_verification": "failed",
        "replica": "failed",
        "restore_drill": "failed",
    }
    assert result["healthy"] is False
    assert result["status"] == "attention"


def test_in_progress_verification_is_unknown():
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    result = recovery_freshness_snapshot(
        daily_backup=None,
        daily_backup_capture="missing",
        full_verification={"run_id": 2, "status": "running", "finished_at": None},
        replica=None,
        now=now,
    )

    assert result["sources"]["full_verification"]["status"] == "unknown"
    assert result["sources"]["full_verification"]["reason"] == "verification_run_incomplete"


def test_all_policy_qualified_synthetic_evidence_is_current():
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    result = recovery_freshness_snapshot(
        daily_backup={"run_id": 1, "status": "ok", "finished_at": now.isoformat()},
        daily_backup_capture="present",
        full_verification={"run_id": 2, "status": "ok", "finished_at": now.isoformat()},
        replica={"status": "completed", "finished_at": now.isoformat()},
        restore_drill={"status": "passed", "finished_at": now.isoformat(), "synthetic": False},
        now=now,
    )

    assert {source["status"] for source in result["sources"].values()} == {"current"}
    assert result["healthy"] is True
    assert result["status"] == "healthy"


def test_health_snapshot_uses_latest_persisted_real_restore_drill(tmp_path, monkeypatch):
    p = _prepared_health(tmp_path, monkeypatch)
    finished = datetime.now(timezone.utc).isoformat()
    evidence_dir = p.reports / "restore-drills"
    evidence_dir.mkdir()
    (evidence_dir / "restore-drill-1.json").write_text(json.dumps({
        "schema": 1,
        "status": "passed",
        "finished_at_utc": finished,
        "fixture": {"synthetic": False, "temporary": True, "bounded": True, "real_backup": True},
        "evidence": {"synthetic": False, "persisted": True, "run_id": "fixture-run"},
    }), encoding="utf-8")

    source = health_snapshot(p)["metrics"]["recovery_freshness"]["sources"]["restore_drill"]

    assert source["status"] == "current"
    assert source["timestamp"] == finished
    assert source["evidence"]["evidence_type"] == "durable"


def test_health_snapshot_does_not_count_synthetic_restore_drill_json(tmp_path, monkeypatch):
    p = _prepared_health(tmp_path, monkeypatch)
    evidence_dir = p.reports / "restore-drills"
    evidence_dir.mkdir()
    (evidence_dir / "restore-drill-1.json").write_text(json.dumps({
        "schema": 1,
        "status": "passed",
        "finished_at_utc": datetime.now(timezone.utc).isoformat(),
        "fixture": {"synthetic": True, "temporary": True, "bounded": True, "real_backup": False},
        "evidence": {"synthetic": True, "persisted": True, "run_id": "fixture-run"},
    }), encoding="utf-8")

    source = health_snapshot(p)["metrics"]["recovery_freshness"]["sources"]["restore_drill"]

    assert source["status"] == "unknown"
    assert source["reason"] == "synthetic_restore_evidence_not_real"


def test_explicit_stale_replica_state_stays_stale():
    now = datetime(2026, 12, 1, tzinfo=timezone.utc)
    result = recovery_freshness_snapshot(
        daily_backup=None,
        daily_backup_capture="missing",
        full_verification=None,
        replica={"status": "stale"},
        now=now,
    )

    assert result["sources"]["replica"]["status"] == "stale"
    assert result["sources"]["replica"]["reason"] == "replica_manifest_stale"


def _prepared_health(tmp_path, monkeypatch):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    (p.config / "config.yaml").write_text("safety:\n  minimum_free_gb: 0\n", encoding="utf-8")
    monkeypatch.setattr("localvault.health.disk_usage", lambda _: type("Usage", (), {"total": 100, "used": 20, "free": 80})())
    monkeypatch.setattr("localvault.health._has_ready_daily_task", lambda _cfg: True)
    return p


def _insert_run(p, source, mode, status, finished_at):
    started_at = finished_at or datetime.now(timezone.utc).isoformat()
    with db.connect(p.db) as conn:
        cursor = conn.execute(
            "INSERT INTO backup_runs (source,mode,started_at,finished_at,status) VALUES (?,?,?,?,?)",
            (source, mode, started_at, finished_at, status),
        )
        return int(cursor.lastrowid)


def _create_manifest_table(p):
    with db.connect(p.db) as conn:
        conn.execute(
            "CREATE TABLE IF NOT EXISTS backup_manifests (run_id INTEGER PRIMARY KEY REFERENCES backup_runs(id), payload TEXT NOT NULL, sha256 TEXT NOT NULL)"
        )


def _insert_manifest(p, run_id):
    with db.connect(p.db) as conn:
        conn.execute(
            "INSERT INTO backup_manifests (run_id,payload,sha256) VALUES (?,?,?)",
            (run_id, "synthetic capture evidence", "0" * 64),
        )
