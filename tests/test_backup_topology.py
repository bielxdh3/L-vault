from datetime import datetime, timezone

from localvault.backup_score import evaluate_backup_score
from localvault.backup_topology import build_backup_copies


def _evidence():
    now = datetime(2026, 12, 5, tzinfo=timezone.utc)
    timestamp = now.isoformat()
    return now, {
        "sources": {
            "daily_backup": {"status": "current", "timestamp": timestamp},
            "full_verification": {"status": "stale", "timestamp": timestamp},
            "replica": {"status": "current", "timestamp": timestamp},
        }
    }


def test_build_backup_copies_uses_explicit_domains_and_only_current_evidence():
    now, freshness = _evidence()
    digest = "a" * 64
    freshness["sources"]["replica"]["evidence"] = {
        "replica_status": "completed",
        "manifest_sha256": digest,
        "manifest_verification": {"status": "verified", "manifest_sha256": digest},
    }
    config = {
        "copies": [
            {
                "copy_id": "vault",
                "failure_domain": "workstation-disk",
                "media_type": "disk",
                "off_device": False,
                "off_site": False,
                "evidence_source": "local_vault",
            },
            {
                "copy_id": "replica",
                "failure_domain": "backup-disk",
                "media_type": "external-disk",
                "off_device": True,
                "off_site": False,
                "evidence_source": "replica",
            },
            {
                "copy_id": "archive",
                "failure_domain": "cloud-account",
                "media_type": "object-storage",
                "off_device": True,
                "off_site": True,
            },
            {
                "copy_id": "duplicate-domain",
                "failure_domain": " BACKUP-DISK ",
                "media_type": "external-disk",
            },
        ]
    }
    replica_status = {
        "status": "completed",
        "configured": True,
        "schema_version": 2,
        "manifest_sha256": digest,
        "manifest_verification": {"status": "verified", "manifest_sha256": digest},
    }

    copies, rows, errors = build_backup_copies(config, freshness, replica_status, local_reachable=True)
    result = evaluate_backup_score(copies, as_of=now)

    assert errors == []
    assert result.independent_copy_count == 3
    assert result.backup_evidence.score == 11
    assert copies[0].integrity_verified is None
    assert copies[1].integrity_verified is True
    assert copies[2].last_backup_at is None
    assert copies[2].reachable is None
    assert copies[2].integrity_verified is None
    assert rows[0]["verification_status"] == "stale"
    assert rows[1]["verification_status"] == "verified"
    assert rows[2]["freshness_status"] == "unknown"


def test_replica_freshness_does_not_use_a_timestamp_without_digest_bound_verification():
    now, freshness = _evidence()
    digest = "b" * 64
    freshness["sources"]["replica"]["evidence"] = {
        "replica_status": "completed",
        "manifest_sha256": "c" * 64,
        "manifest_verification": {"status": "verified", "manifest_sha256": "c" * 64},
    }
    copies, rows, errors = build_backup_copies(
        {
            "copies": [
                {"copy_id": "replica", "failure_domain": "usb-disk", "evidence_source": "replica"}
            ]
        },
        freshness,
        {
            "status": "completed",
            "configured": True,
            "schema_version": 2,
            "manifest_sha256": digest,
            "manifest_verification": {"status": "verified", "manifest_sha256": digest},
        },
        local_reachable=True,
    )

    assert errors == []
    assert copies[0].last_backup_at is None
    assert copies[0].integrity_verified is True
    assert rows[0]["freshness_status"] == "unknown"


def test_duplicate_evidence_source_is_not_reused_for_multiple_declared_copies():
    now, freshness = _evidence()
    copies, rows, errors = build_backup_copies(
        {
            "copies": [
                {"copy_id": "primary", "failure_domain": "disk-a", "evidence_source": "local_vault"},
                {"copy_id": "alias", "failure_domain": "disk-b", "evidence_source": "local_vault"},
            ]
        },
        freshness,
        None,
        local_reachable=True,
    )

    assert len(copies) == 2
    assert all(copy.last_backup_at is None and copy.reachable is None for copy in copies)
    assert all(row["evidence_source"] == "unknown" for row in rows)
    assert len(errors) == 1
    assert "Only one copy may use evidence_source local_vault" in errors[0]["message"]


def test_build_backup_copies_rejects_invalid_values_and_path_aliases():
    now, freshness = _evidence()
    copies, _rows, errors = build_backup_copies(
        {
            "copies": [
                {"copy_id": "bad-bool", "off_site": "false"},
                {"copy_id": "bad-source", "evidence_source": "path"},
                {"copy_id": "bad-path", "path": "E:/backup"},
                {"copy_id": "good", "failure_domain": "disk-a"},
            ]
        },
        freshness,
        None,
        local_reachable=True,
    )

    result = evaluate_backup_score(copies, as_of=now)
    assert [copy.copy_id for copy in copies] == ["good"]
    assert result.independent_copy_count == 1
    assert len(errors) == 3
    assert all(error["action"] for error in errors)


def test_legacy_missing_topology_keeps_zero_copy_advisory_score():
    now, freshness = _evidence()
    copies, rows, errors = build_backup_copies(None, freshness, None, local_reachable=True)

    result = evaluate_backup_score(copies, as_of=now)

    assert copies == ()
    assert rows == []
    assert errors == []
    assert result.independent_copy_count == 0
    assert result.score == 0
