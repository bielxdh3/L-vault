"""Read-only projection of recovery evidence and its source-specific freshness."""

from __future__ import annotations

from datetime import datetime, timedelta, timezone
from typing import Any, Mapping


FRESHNESS_WINDOWS_DAYS = {
    "daily_backup": 30,
    "full_verification": 30,
    "replica": 30,
    "restore_drill": 90,
}


def recovery_freshness_snapshot(
    *,
    daily_backup: Mapping[str, Any] | None,
    daily_backup_capture: str,
    full_verification: Mapping[str, Any] | None,
    replica: Mapping[str, Any] | None,
    restore_drill: Mapping[str, Any] | None = None,
    now: datetime | None = None,
) -> dict[str, Any]:
    """Project existing evidence without opening or changing recovery data."""
    reference_time = now or datetime.now(timezone.utc)
    if reference_time.tzinfo is None or reference_time.utcoffset() is None:
        raise ValueError("now must be timezone-aware")
    reference_time = reference_time.astimezone(timezone.utc)

    sources = {
        "daily_backup": _daily_backup(daily_backup, daily_backup_capture, reference_time),
        "full_verification": _verification(full_verification, reference_time),
        "replica": _replica(replica, reference_time),
        "restore_drill": _restore_drill(restore_drill, reference_time),
    }
    healthy = all(source["status"] == "current" for source in sources.values())
    return {
        "status": "healthy" if healthy else "attention",
        "healthy": healthy,
        "sources": sources,
        "gaps": [
            {"source": name, "status": source["status"], "reason": source["reason"]}
            for name, source in sources.items()
            if source["status"] != "current"
        ],
    }


def _daily_backup(
    run: Mapping[str, Any] | None, capture: str, now: datetime
) -> dict[str, Any]:
    run_status = run.get("status") if run is not None else None
    evidence = {
        "run_id": run.get("run_id") if run is not None else None,
        "run_status": run_status,
        "capture_manifest": capture,
    }
    if run is None:
        return _result(
            "daily_backup", "missing", "backup_runs + backup_manifests.run_id",
            None, "backup_run_missing", evidence,
        )
    if run_status in {"warning", "failed", "interrupted"}:
        return _result(
            "daily_backup", "failed", "backup_runs + backup_manifests.run_id",
            run.get("finished_at"), "backup_run_failed", evidence,
        )
    if run_status != "ok":
        return _result(
            "daily_backup", "unknown", "backup_runs + backup_manifests.run_id",
            run.get("finished_at"), "backup_run_incomplete", evidence,
        )
    if capture == "missing":
        return _result(
            "daily_backup", "missing", "backup_runs + backup_manifests.run_id",
            run.get("finished_at"), "capture_manifest_missing", evidence,
        )
    if capture != "present":
        state = "failed" if capture == "failed" else "unknown"
        reason = "capture_evidence_failed" if state == "failed" else "capture_evidence_unknown"
        return _result(
            "daily_backup", state, "backup_runs + backup_manifests.run_id",
            run.get("finished_at"), reason, evidence,
        )
    return _freshness_result(
        "daily_backup", "backup_runs + backup_manifests.run_id",
        run.get("finished_at"), now, evidence,
    )


def _verification(run: Mapping[str, Any] | None, now: datetime) -> dict[str, Any]:
    evidence_source = "backup_runs[source=vault,mode=verify_full]"
    if run is None:
        return _result(
            "full_verification", "missing", evidence_source, None,
            "verification_run_missing", {},
        )
    evidence = {"run_id": run.get("run_id"), "run_status": run.get("status")}
    if run.get("status") in {"warning", "failed", "interrupted"}:
        return _result(
            "full_verification", "failed", evidence_source, run.get("finished_at"),
            "verification_run_failed", evidence,
        )
    if run.get("status") != "ok":
        return _result(
            "full_verification", "unknown", evidence_source, run.get("finished_at"),
            "verification_run_incomplete", evidence,
        )
    return _freshness_result(
        "full_verification", evidence_source, run.get("finished_at"), now, evidence,
    )


def _replica(replica: Mapping[str, Any] | None, now: datetime) -> dict[str, Any]:
    evidence_source = "replica_status manifest"
    status = str(replica.get("status", "unknown")) if replica is not None else "missing"
    evidence = {
        "replica_status": status,
        "configured": replica.get("configured") if replica is not None else None,
        "manifest": replica.get("manifest") if replica is not None else None,
    }
    if replica is None or status in {"not_configured", "unavailable"}:
        reason = "replica_status_missing" if replica is None else f"replica_{status}"
        return _result("replica", "missing", evidence_source, None, reason, evidence)
    if status == "stale":
        return _result("replica", "stale", evidence_source, None, "replica_manifest_stale", evidence)
    if status in {"incomplete", "rejected", "low_space"}:
        return _result("replica", "failed", evidence_source, None, "replica_manifest_failed", evidence)
    if status != "completed":
        return _result("replica", "unknown", evidence_source, None, "replica_status_unrecognized", evidence)
    if replica.get("schema_version") == 2:
        digest = replica.get("manifest_sha256")
        if (
            isinstance(digest, str)
            and len(digest) == 64
            and all(character in "0123456789abcdef" for character in digest)
        ):
            evidence["manifest_sha256"] = digest
        verification = replica.get("manifest_verification")
        if verification is None or (
            isinstance(verification, Mapping)
            and verification.get("status") == "missing"
        ):
            return _result("replica", "unknown", evidence_source, None, "replica_manifest_verification_missing", evidence)
        if not isinstance(verification, Mapping) or verification.get("status") != "verified":
            return _result("replica", "unknown", evidence_source, None, "replica_manifest_verification_invalid", evidence)
        if not isinstance(digest, str) or not digest or verification.get("manifest_sha256") != digest:
            return _result("replica", "unknown", evidence_source, None, "replica_manifest_verification_invalid", evidence)
        evidence["manifest_sha256"] = digest
        evidence["manifest_verification"] = dict(verification)
        manifest = replica.get("manifest")
        operation = manifest.get("operation") if isinstance(manifest, Mapping) else None
        timestamp = operation.get("completed_at") if isinstance(operation, Mapping) else None
    else:
        timestamp = replica.get("finished_at") or replica.get("timestamp")
    if timestamp is None:
        return _result("replica", "unknown", evidence_source, None, "replica_timestamp_missing", evidence)
    return _freshness_result("replica", evidence_source, timestamp, now, evidence)


def _restore_drill(drill: Mapping[str, Any] | None, now: datetime) -> dict[str, Any]:
    if drill is None:
        return _result("restore_drill", "missing", "durable restore-drill record", None, "restore_evidence_missing", {})
    status = str(drill.get("status", "unknown"))
    fixture = drill.get("fixture")
    fixture = fixture if isinstance(fixture, Mapping) else {}
    source_evidence = drill.get("evidence")
    source_evidence = source_evidence if isinstance(source_evidence, Mapping) else {}
    synthetic = (
        drill.get("synthetic") is True
        or fixture.get("synthetic") is True
        or source_evidence.get("synthetic") is True
        or source_evidence.get("persisted") is False
    )
    timestamp = drill.get("finished_at_utc") or drill.get("finished_at")
    evidence_source = "synthetic recovery-test output" if synthetic else "durable restore-drill record"
    evidence = {
        "restore_status": status,
        "evidence_type": "synthetic" if synthetic else "durable",
    }
    if "fixture" in drill:
        evidence["fixture"] = dict(fixture)
    if "evidence" in drill:
        evidence["source_evidence"] = dict(source_evidence)
    if synthetic:
        evidence["synthetic"] = True
        evidence["persisted"] = False
        evidence["real_restore_points_available"] = False
    if synthetic:
        parsed = _parse_aware_datetime(timestamp)
        return _result(
            "restore_drill", "unknown", evidence_source,
            parsed.isoformat() if parsed is not None else None,
            "synthetic_restore_evidence_not_real", evidence,
        )
    if status in {"failed", "restore_drill_failed"}:
        return _result(
            "restore_drill", "failed", evidence_source, timestamp,
            "restore_drill_failed", evidence,
        )
    if status not in {"passed", "ok", "restore_drill_passed"}:
        return _result(
            "restore_drill", "unknown", evidence_source, timestamp,
            "restore_status_unrecognized", evidence,
        )
    return _freshness_result("restore_drill", evidence_source, timestamp, now, evidence)


def _freshness_result(
    source: str,
    evidence_source: str,
    timestamp: Any,
    now: datetime,
    evidence: Mapping[str, Any],
) -> dict[str, Any]:
    parsed = _parse_aware_datetime(timestamp)
    if parsed is None:
        return _result(
            source, "unknown", evidence_source, None,
            "timestamp_missing_or_invalid", evidence,
        )
    age = now - parsed
    if age < timedelta(0):
        return _result(
            source, "failed", evidence_source, parsed.isoformat(),
            "timestamp_in_future", evidence,
        )
    max_age_days = FRESHNESS_WINDOWS_DAYS[source]
    age_days = age.total_seconds() / 86400
    status = "stale" if age > timedelta(days=max_age_days) else "current"
    reason = "evidence_stale" if status == "stale" else "evidence_current"
    result = _result(source, status, evidence_source, parsed.isoformat(), reason, evidence)
    result["age_days"] = round(age_days, 2)
    return result


def _result(
    source: str,
    status: str,
    evidence_source: str,
    timestamp: Any,
    reason: str,
    evidence: Mapping[str, Any],
) -> dict[str, Any]:
    return {
        "source": source,
        "status": status,
        "evidence_source": evidence_source,
        "timestamp": timestamp,
        "max_age_days": FRESHNESS_WINDOWS_DAYS[source],
        "age_days": None,
        "reason": reason,
        "evidence": dict(evidence),
    }


def _parse_aware_datetime(value: Any) -> datetime | None:
    if not value:
        return None
    try:
        parsed = value if isinstance(value, datetime) else datetime.fromisoformat(str(value).replace("Z", "+00:00"))
    except (TypeError, ValueError):
        return None
    if parsed.tzinfo is None or parsed.utcoffset() is None:
        return None
    return parsed.astimezone(timezone.utc)
