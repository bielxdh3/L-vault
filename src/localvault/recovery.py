from __future__ import annotations

import ctypes
import email.policy
import json
import os
import shutil
import stat
import tempfile
import uuid
from datetime import datetime, timedelta, timezone
from email.message import EmailMessage
from pathlib import Path
from typing import Callable, Mapping
from zipfile import ZipFile

from . import db
from .config import ensure_directories, paths
from .gmail_takeout import ingest_gmail_takeout
from .photos import ingest_photos_takeout
from .reports import RunReport
from .restore import (
    MAX_ITEMS,
    MANIFEST_NAME,
    RestoreValidationError,
    _is_link_or_reparse,
    _reject_link_components,
    execute_restore,
    plan_restore,
)
from .utils import atomic_write_text, sha256_file, utc_now
from .verify import verify_vault


RECOVERY_SAMPLE_LIMIT = MAX_ITEMS
RECOVERY_FAILURE_LIMIT = 20
RECOVERY_EVIDENCE_DIR = Path.home() / ".localvault" / "recovery-tests"
RECOVERY_FREQUENCIES = {"daily": timedelta(days=1), "weekly": timedelta(days=7)}
DEFAULT_RECOVERY_DRILL_SAMPLE_SIZE = 20
DEFAULT_RECOVERY_DRILL_MAX_BYTES = 1024 ** 3
RECOVERY_DRILL_MAX_BYTES = 10 * 1024 ** 3
RECOVERY_DRILL_EVIDENCE_DIR = "restore-drills"


def run_recovery_test(
    sample_size: int = RECOVERY_SAMPLE_LIMIT,
    frequency: str | None = None,
    *,
    hash_file: Callable[[Path], str] = sha256_file,
) -> dict[str, object]:
    """Run a bounded recovery drill entirely inside an ephemeral synthetic root."""
    if type(sample_size) is not int or not 1 <= sample_size <= RECOVERY_SAMPLE_LIMIT:
        raise ValueError(f"sample_size must be an integer between 1 and {RECOVERY_SAMPLE_LIMIT}.")
    if frequency is not None and frequency not in RECOVERY_FREQUENCIES:
        raise ValueError("frequency must be 'daily' or 'weekly'.")

    now = datetime.now(timezone.utc)
    frequency_policy = _recovery_frequency_policy(frequency, now)
    if frequency_policy and frequency_policy["not_due"]:
        return {
            "schema": 2,
            "status": "not_due",
            "synthetic_status": "synthetic_not_run",
            "checked_at_utc": now.isoformat(),
            "frequency_policy": frequency_policy,
            "evidence": {"format": "json", "synthetic": True, "persisted": False},
        }

    run_id = uuid.uuid4().hex
    started_at = utc_now()
    failures: list[dict[str, str]] = []
    stages: dict[str, dict[str, object]] = {}
    with tempfile.TemporaryDirectory(prefix="localvault-recovery-") as temp_root:
        root = Path(temp_root) / "fixture"
        destination = Path(temp_root) / "restore"
        p = ensure_directories(root)
        db.init_db(p.db)
        archive = _write_fixture_zip(p.google_takeout_inbox / "synthetic-takeout.zip")

        ingest_report = RunReport(source="synthetic", mode="recovery_ingest")
        for ingest, file_class in (
            (ingest_photos_takeout, "photo-ingestion"),
            (ingest_gmail_takeout, "email-ingestion"),
        ):
            before_errors = len(ingest_report.errors)
            try:
                ingest(p, ingest_report, zip_paths=[archive])
            except Exception as exc:
                _record_failure(failures, "ingestion", file_class, archive.name, exc)
            for error in ingest_report.errors[before_errors:]:
                _record_failure(failures, "ingestion", file_class, Path(error["item_path"]).name, error["error"])
        if not any(item["stage"] == "ingestion" for item in failures) and ingest_report.imported_count == 0:
            _record_failure(failures, "ingestion", "takeout-archive", archive.name, "Synthetic fixture produced no imported files.")
        stages["ingestion"] = {
            "status": "failed" if any(item["stage"] == "ingestion" for item in failures) else "passed",
            "imported": ingest_report.imported_count,
            "skipped_duplicates": ingest_report.skipped_duplicates,
        }

        verify_report = RunReport(source="vault", mode="verify_full")
        try:
            verify_vault(p, verify_report, hash_file=hash_file)
        except Exception as exc:
            if hash_file is not sha256_file:
                raise
            _record_failure(failures, "integrity", "vault-index", "vault-index", exc)
        integrity_verified = verify_report.failed_count == 0 and verify_report.imported_count > 0
        for error in verify_report.errors:
            _record_failure(failures, "integrity", _file_class(error["item_path"]), Path(error["item_path"]).name, error["error"])
        if verify_report.imported_count == 0 and not any(item["stage"] == "integrity" for item in failures):
            _record_failure(failures, "integrity", "vault-index", "vault-index", "No indexed files were verified.")
        stages["integrity"] = {
            "status": "passed" if integrity_verified and not any(item["stage"] == "integrity" for item in failures) else "failed",
            "checked": verify_report.imported_count,
            "errors": verify_report.failed_count,
        }

        restore_result = None
        restore_drill_passed = False
        selected_source_paths: set[Path] = set()
        selected_sample: dict[str, object] = {
            "limit": sample_size,
            "order": "vault index id ascending",
            "count": 0,
            "items": [],
        }
        if integrity_verified:
            try:
                plan = plan_restore(p, destination, limit=sample_size)
                selected_source_paths = {item.source_path for item in plan.items}
                selected_sample = _selected_sample(plan, p.root / "vault", sample_size)
                restore_result = execute_restore(p, plan)
                restore_counts = restore_result.public()["counts"]
                restore_drill_passed = (
                    restore_result.status == "completed"
                    and restore_counts["selected"] > 0
                    and restore_counts["copied"] == restore_counts["selected"]
                    and restore_counts["errors"] == 0
                )
                for item in plan.items:
                    if item.status == "error":
                        _record_failure(
                            failures,
                            "restore",
                            _file_class(item.source_path),
                            _relative_item_path(item.source_path, p.root / "vault"),
                            item.error or "Restore item failed without an error message.",
                        )
                if not restore_drill_passed and not any(item["stage"] == "restore" for item in failures):
                    _record_failure(failures, "restore", "restore-output", "restore-plan", "Synthetic restore did not complete all selected files.")
            except Exception as exc:
                _record_failure(failures, "restore", "restore-output", "restore-plan", exc)
            stages["restore"] = {
                "status": "passed" if restore_drill_passed and not any(item["stage"] == "restore" for item in failures) else "failed",
                "selected": selected_sample["count"],
                "copied": restore_result.public()["counts"]["copied"] if restore_result else 0,
                "bytes": restore_result.public()["counts"]["bytes"] if restore_result else 0,
                "errors": restore_result.public()["counts"]["errors"] if restore_result else 1,
            }
        else:
            stages["restore"] = {"status": "not_run", "reason": "Integrity stage did not pass."}

        if restore_result is not None:
            try:
                verification_failures = _restore_match_failures(
                    p,
                    destination,
                    source_paths=selected_source_paths,
                    hash_file=hash_file,
                )
                for failure in verification_failures:
                    _record_failure(failures, "verification", failure["file_class"], failure["item_path"], failure["error"])
                stages["verification"] = {
                    "status": "passed" if not verification_failures else "failed",
                    "checked": selected_sample["count"],
                    "errors": len(verification_failures),
                }
            except Exception as exc:
                if hash_file is not sha256_file:
                    raise
                _record_failure(failures, "verification", "restored-file", "restore-output", exc)
                stages["verification"] = {"status": "failed", "checked": 0, "errors": 1}
        else:
            stages["verification"] = {"status": "not_run", "reason": "Restore stage did not produce a result."}

        restore_drill_passed = stages["restore"]["status"] == "passed" and stages["verification"]["status"] == "passed"
        visible_failures = failures[:RECOVERY_FAILURE_LIMIT]
        stage_statuses = [stages[name]["status"] for name in ("ingestion", "integrity", "restore", "verification")]
        result = {
            "schema": 2,
            "status": "passed" if stage_statuses == ["passed"] * 4 and not failures else "failed",
            "synthetic_status": "synthetic_passed" if stage_statuses == ["passed"] * 4 and not failures else "synthetic_failed",
            "started_at_utc": started_at,
            "finished_at_utc": utc_now(),
            "integrity_verified": stages["integrity"]["status"] == "passed",
            "restore_drill_passed": restore_drill_passed,
            "stages": {name: stages[name] for name in ("ingestion", "integrity", "restore", "verification")},
            "integrity": {
                "status": "integrity_verified" if stages["integrity"]["status"] == "passed" else "integrity_failed",
                "checked": verify_report.imported_count,
                "errors": verify_report.failed_count,
            },
            "restore": {
                "status": "restore_drill_passed" if restore_drill_passed else "restore_drill_failed",
                "selected": restore_result.public()["counts"]["selected"] if restore_result else 0,
                "copied": restore_result.public()["counts"]["copied"] if restore_result else 0,
                "bytes": restore_result.public()["counts"]["bytes"] if restore_result else 0,
            },
            "selected_sample": selected_sample,
            "frequency_policy": frequency_policy,
            "fixture": {"synthetic": True, "temporary": True, "bounded": True, "real_backup": False},
            "evidence": {"format": "json", "synthetic": True, "persisted": True, "run_id": run_id},
            "failures": visible_failures,
            "errors": [f"{item['stage']}: {item['error']}" for item in visible_failures[:5]],
        }
        report_path = RECOVERY_EVIDENCE_DIR / f"recovery-{run_id}.json"
        atomic_write_text(report_path, json.dumps(result, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return result


def run_restore_drill(
    root: Path,
    sample_size: int = DEFAULT_RECOVERY_DRILL_SAMPLE_SIZE,
    frequency: str | None = None,
    max_bytes: int = DEFAULT_RECOVERY_DRILL_MAX_BYTES,
    *,
    synthetic: bool = False,
    backup_run_id: int | None = None,
) -> dict[str, object]:
    """Restore and verify a bounded sample from this vault in temporary storage."""
    if type(sample_size) is not int or not 1 <= sample_size <= RECOVERY_SAMPLE_LIMIT:
        raise ValueError(f"sample_size must be an integer between 1 and {RECOVERY_SAMPLE_LIMIT}.")
    if type(max_bytes) is not int or not 1 <= max_bytes <= RECOVERY_DRILL_MAX_BYTES:
        raise ValueError(f"max_bytes must be an integer between 1 and {RECOVERY_DRILL_MAX_BYTES}.")
    if frequency is not None and frequency not in RECOVERY_FREQUENCIES:
        raise ValueError("frequency must be 'daily' or 'weekly'.")
    if backup_run_id is not None and (type(backup_run_id) is not int or backup_run_id < 1):
        raise ValueError("backup_run_id must be a positive integer.")

    p = paths(Path(root).expanduser())
    now = datetime.now(timezone.utc)
    frequency_policy = _restore_drill_frequency_policy(p.root, frequency, now, synthetic=synthetic)
    if frequency_policy and frequency_policy["not_due"]:
        return {
            "schema": 1,
            "status": "not_due",
            "started_at_utc": None,
            "finished_at_utc": now.isoformat(),
            "frequency_policy": frequency_policy,
            "fixture": {"synthetic": synthetic, "temporary": True, "bounded": True, "real_backup": not synthetic},
            "evidence": {
                "format": "json", "synthetic": synthetic, "persisted": False,
                "backup_manifest": {"status": "not_run", "run_id": backup_run_id}
                if backup_run_id is not None else {"status": "unlinked"},
            },
        }

    run_id = uuid.uuid4().hex
    started_at = utc_now()
    vault_root = p.root / "vault"
    selected_sample: dict[str, object] = {
        "limit": sample_size,
        "max_bytes": max_bytes,
        "order": "vault index id ascending",
        "count": 0,
        "total_bytes": 0,
        "items": [],
    }
    stages: dict[str, dict[str, object]] = {
        "preflight": {"status": "not_run"},
        "restore": {"status": "not_run"},
        "verification": {"status": "not_run"},
        "cleanup": {"status": "pending"},
    }
    failures: list[dict[str, str]] = []
    restore_counts = {"selected": 0, "copied": 0, "errors": 0, "bytes": 0}
    backup_manifest = (
        {"status": "not_run", "run_id": backup_run_id}
        if backup_run_id is not None else {"status": "unlinked"}
    )
    try:
        temporary = tempfile.TemporaryDirectory(prefix="localvault-restore-drill-")
    except Exception as exc:
        _record_failure(failures, "preflight", "temporary-storage", "temporary-storage", exc)
        stages["preflight"] = {"status": "failed", "selected": 0, "bytes": 0, "max_bytes": max_bytes}
        stages["cleanup"] = {"status": "passed", "temporary_data_removed": True}
        result = _restore_drill_report(
            run_id, started_at, synthetic, frequency_policy, selected_sample, stages, restore_counts, failures,
            "failed", backup_manifest,
        )
        _persist_restore_drill(p.root, result)
        return result
    destination = Path(temporary.name) / "restore"
    plan = None
    try:
        try:
            if backup_run_id is not None:
                backup_manifest = {"status": "failed", "run_id": backup_run_id}
            plan = plan_restore(p, destination, limit=sample_size, backup_run_id=backup_run_id)
            if plan.backup_manifest is not None:
                backup_manifest = {"status": "verified", **plan.backup_manifest}
            selected_sample = _selected_sample(plan, vault_root, sample_size)
            selected_sample["max_bytes"] = max_bytes
            restore_counts["selected"] = len(plan.items)
            checked_sources: list[tuple[Path, int]] = []
            if not plan.items:
                _record_failure(failures, "preflight", "vault-index", "vault-index", "No indexed files are eligible for restoration.")
            for item in plan.items:
                if item.status == "error":
                    _record_failure(
                        failures,
                        "preflight",
                        _file_class(item.source_path),
                        _relative_item_path(item.source_path, vault_root),
                        item.error or "Restore selection rejected this source file.",
                    )
                    continue
                try:
                    source_info = os.lstat(item.source_path)
                except OSError as exc:
                    _record_failure(
                        failures,
                        "preflight",
                        _file_class(item.source_path),
                        _relative_item_path(item.source_path, vault_root),
                        exc,
                    )
                    continue
                if _is_link_or_reparse(source_info) or not stat.S_ISREG(source_info.st_mode):
                    _record_failure(
                        failures,
                        "preflight",
                        _file_class(item.source_path),
                        _relative_item_path(item.source_path, vault_root),
                        "Indexed source is not a regular non-link file.",
                    )
                    continue
                checked_sources.append((item.source_path, source_info.st_size))
                if source_info.st_size != item.source_size:
                    _record_failure(
                        failures,
                        "preflight",
                        _file_class(item.source_path),
                        _relative_item_path(item.source_path, vault_root),
                        "Indexed source size does not match the actual file size.",
                    )
            selected_sample["total_bytes"] = sum(size for _path, size in checked_sources)
            if selected_sample["total_bytes"] > max_bytes:
                cumulative_bytes = 0
                for source_path, size in checked_sources:
                    cumulative_bytes += size
                    if cumulative_bytes > max_bytes:
                        _record_failure(
                            failures,
                            "preflight",
                            _file_class(source_path),
                            _relative_item_path(source_path, vault_root),
                            f"Selected sample exceeds the {max_bytes}-byte drill limit.",
                        )
                        break
            stages["preflight"] = {
                "status": "failed" if failures else "passed",
                "selected": len(plan.items),
                "bytes": selected_sample["total_bytes"],
                "max_bytes": max_bytes,
            }
            if stages["preflight"]["status"] == "passed":
                free_bytes = shutil.disk_usage(temporary.name).free
                if free_bytes < selected_sample["total_bytes"]:
                    _record_failure(
                        failures,
                        "preflight",
                        "temporary-storage",
                        "temporary-storage",
                        "The temporary destination does not have enough free space for the selected sample.",
                    )
                    stages["preflight"]["status"] = "failed"
                    stages["preflight"]["free_bytes"] = free_bytes
        except Exception as exc:
            _record_failure(failures, "preflight", "vault-index", "vault-index", exc)
            stages["preflight"] = {"status": "failed", "selected": 0, "bytes": 0, "max_bytes": max_bytes}

        selected_source_paths = {item.source_path for item in plan.items} if plan is not None else set()
        if stages["preflight"]["status"] == "passed":
            try:
                result = execute_restore(p, plan)
                restore_counts = result.public()["counts"]
                for item in plan.items:
                    if item.status == "error":
                        _record_failure(
                            failures,
                            "restore",
                            _file_class(item.source_path),
                            _relative_item_path(item.source_path, vault_root),
                            item.error or "Restore item failed without an error message.",
                        )
                restored = result.status == "completed" and restore_counts["copied"] == restore_counts["selected"] and restore_counts["errors"] == 0
                if not restored and not any(item["stage"] == "restore" for item in failures):
                    _record_failure(failures, "restore", "restore-output", "restore-output", "Not every selected file was restored.")
                stages["restore"] = {
                    "status": "passed" if restored else "failed",
                    "selected": restore_counts["selected"],
                    "copied": restore_counts["copied"],
                    "errors": restore_counts["errors"],
                    "bytes": restore_counts["bytes"],
                }
            except Exception as exc:
                _record_failure(failures, "restore", "restore-output", "restore-output", exc)
                stages["restore"] = {"status": "failed", "selected": len(plan.items), "copied": 0, "errors": 1, "bytes": 0}

            if stages["restore"]["status"] == "passed":
                try:
                    verification_failures = _restore_match_failures(p, destination, source_paths=selected_source_paths)
                    verification_failures.extend(_restore_structure_failures(destination, plan, vault_root))
                    for failure in verification_failures:
                        _record_failure(failures, "verification", failure["file_class"], failure["item_path"], failure["error"])
                    stages["verification"] = {
                        "status": "passed" if not verification_failures else "failed",
                        "checked": len(selected_source_paths),
                        "errors": len(verification_failures),
                    }
                except Exception as exc:
                    _record_failure(failures, "verification", "restored-file", "restore-output", exc)
                    stages["verification"] = {"status": "failed", "checked": 0, "errors": 1}
            else:
                stages["verification"] = {"status": "not_run", "reason": "Restore stage did not pass."}

        result = _restore_drill_report(
            run_id, started_at, synthetic, frequency_policy, selected_sample, stages, restore_counts, failures,
            "running", backup_manifest,
        )
        _persist_restore_drill(p.root, result)
    finally:
        try:
            temporary.cleanup()
            stages["cleanup"] = {"status": "passed", "temporary_data_removed": True}
        except Exception as exc:
            _record_failure(failures, "cleanup", "temporary-restore", "temporary-restore", exc)
            stages["cleanup"] = {"status": "failed", "temporary_data_removed": False}

    status = "passed" if all(stages[name]["status"] == "passed" for name in stages) and not failures else "failed"
    result = _restore_drill_report(
        run_id, started_at, synthetic, frequency_policy, selected_sample, stages, restore_counts, failures,
        status, backup_manifest,
    )
    _persist_restore_drill(p.root, result)
    return result


def _restore_drill_report(
    run_id: str,
    started_at: str,
    synthetic: bool,
    frequency_policy: dict[str, object] | None,
    selected_sample: dict[str, object],
    stages: dict[str, dict[str, object]],
    restore_counts: dict[str, int],
    failures: list[dict[str, str]],
    status: str,
    backup_manifest: dict[str, object],
) -> dict[str, object]:
    return {
        "schema": 1,
        "status": status,
        "started_at_utc": started_at,
        "finished_at_utc": utc_now(),
        "stages": stages,
        "restore": restore_counts,
        "selected_sample": selected_sample,
        "frequency_policy": frequency_policy,
        "fixture": {"synthetic": synthetic, "temporary": True, "bounded": True, "real_backup": not synthetic},
        "evidence": {
            "format": "json", "synthetic": synthetic, "persisted": True, "run_id": run_id,
            "backup_manifest": backup_manifest,
        },
        "failure_count": len(failures),
        "failures": failures[:RECOVERY_FAILURE_LIMIT],
        "failures_truncated": len(failures) > RECOVERY_FAILURE_LIMIT,
        "synthetic_status": (
            f"synthetic_{status}" if synthetic else None
        ),
    }


def latest_restore_drill(root: Path) -> dict[str, object] | None:
    """Return the latest durable restore-drill record, failing closed on corruption."""
    try:
        evidence_dir = _restore_drill_evidence_dir(root)
        if not evidence_dir.exists():
            return None
        _reject_link_components(evidence_dir, "Recovery evidence directory")
        candidates = []
        for path in evidence_dir.glob("restore-drill-*.json"):
            info = os.lstat(path)
            candidates.append((info.st_mtime_ns, path, info))
    except (OSError, RestoreValidationError):
        return _invalid_restore_drill_record()
    if not candidates:
        return None
    _mtime, path, info = max(candidates, key=lambda item: item[0])
    if _is_link_or_reparse(info) or not stat.S_ISREG(info.st_mode):
        return _invalid_restore_drill_record()
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError, UnicodeError):
        return _invalid_restore_drill_record()
    if not _valid_restore_drill_record(value):
        return _invalid_restore_drill_record()
    return value


def _restore_drill_frequency_policy(
    root: Path,
    frequency: str | None,
    now: datetime,
    *,
    synthetic: bool = False,
) -> dict[str, object] | None:
    if frequency is None:
        return None
    interval = RECOVERY_FREQUENCIES[frequency]
    previous = None
    evidence_dir = _restore_drill_evidence_dir(root)
    try:
        for path in evidence_dir.glob("restore-drill-*.json"):
            info = os.lstat(path)
            if _is_link_or_reparse(info) or not stat.S_ISREG(info.st_mode):
                continue
            try:
                record = json.loads(path.read_text(encoding="utf-8"))
            except (OSError, ValueError, UnicodeError):
                continue
            if (
                not _valid_restore_drill_record(record)
                or record["status"] != "passed"
                or record["fixture"]["synthetic"] is not synthetic
            ):
                continue
            timestamp = _parse_recovery_timestamp(record.get("started_at_utc"))
            if timestamp is not None and (previous is None or timestamp > previous):
                previous = timestamp
    except (OSError, RestoreValidationError):
        previous = None
    next_eligible = previous + interval if previous else None
    return {
        "frequency": frequency,
        "interval_seconds": int(interval.total_seconds()),
        "enforced": True,
        "next_eligible_at_utc": next_eligible.isoformat() if next_eligible else None,
        "not_due": next_eligible is not None and now < next_eligible,
    }


def _parse_recovery_timestamp(value: object) -> datetime | None:
    if not value:
        return None
    try:
        parsed = value if isinstance(value, datetime) else datetime.fromisoformat(str(value).replace("Z", "+00:00"))
    except (TypeError, ValueError):
        return None
    if parsed.tzinfo is None or parsed.utcoffset() is None:
        return None
    return parsed.astimezone(timezone.utc)


def _restore_drill_evidence_dir(root: Path) -> Path:
    evidence_dir = paths(Path(root).expanduser()).reports / RECOVERY_DRILL_EVIDENCE_DIR
    _reject_link_components(evidence_dir, "Recovery evidence directory")
    return evidence_dir


def _persist_restore_drill(root: Path, result: Mapping[str, object]) -> Path:
    evidence_dir = _restore_drill_evidence_dir(root)
    evidence_dir.mkdir(parents=True, exist_ok=True)
    _reject_link_components(evidence_dir, "Recovery evidence directory")
    run_id = str(result["evidence"]["run_id"])
    path = evidence_dir / f"restore-drill-{run_id}.json"
    atomic_write_text(path, json.dumps(result, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return path


def _valid_restore_drill_record(value: object) -> bool:
    if not isinstance(value, dict) or value.get("schema") != 1:
        return False
    if value.get("status") not in {"passed", "failed", "running", "unknown"}:
        return False
    fixture = value.get("fixture")
    evidence = value.get("evidence")
    if not isinstance(fixture, Mapping) or not isinstance(evidence, Mapping):
        return False
    synthetic = fixture.get("synthetic")
    if "backup_manifest" in evidence:
        backup_manifest = evidence["backup_manifest"]
        if not isinstance(backup_manifest, Mapping) or backup_manifest.get("status") not in {
            "unlinked", "not_run", "failed", "verified",
        }:
            return False
        link_status = backup_manifest["status"]
        if link_status == "unlinked" and set(backup_manifest) != {"status"}:
            return False
        if link_status in {"not_run", "failed"}:
            if (
                set(backup_manifest) != {"status", "run_id"}
                or type(backup_manifest.get("run_id")) is not int
                or backup_manifest["run_id"] < 1
            ):
                return False
        if link_status == "verified" and (
            set(backup_manifest) != {"status", "run_id", "schema_version", "sha256"}
            or type(backup_manifest.get("run_id")) is not int or backup_manifest["run_id"] < 1
            or type(backup_manifest.get("schema_version")) is not int or backup_manifest["schema_version"] < 1
            or not isinstance(backup_manifest.get("sha256"), str)
            or len(backup_manifest["sha256"]) != 64
            or any(character not in "0123456789abcdef" for character in backup_manifest["sha256"])
        ):
            return False
    return (
        type(synthetic) is bool
        and fixture.get("real_backup") is (not synthetic)
        and fixture.get("temporary") is True
        and fixture.get("bounded") is True
        and evidence.get("synthetic") is synthetic
        and evidence.get("persisted") is True
        and isinstance(evidence.get("run_id"), str)
    )


def _invalid_restore_drill_record() -> dict[str, object]:
    return {
        "schema": 1,
        "status": "unknown",
        "finished_at_utc": None,
        "fixture": {"synthetic": False, "temporary": True, "bounded": True, "real_backup": False},
        "evidence": {"format": "json", "synthetic": False, "persisted": True, "run_id": None},
    }


def _restore_structure_failures(destination: Path, plan, vault_root: Path) -> list[dict[str, str]]:
    vault_root = vault_root.resolve(strict=False)
    expected = {
        item.source_path.relative_to(vault_root).as_posix()
        for item in plan.items
        if item.status == "copied"
    }
    actual: set[str] = set()
    failures: list[dict[str, str]] = []
    for path in destination.rglob("*"):
        relative = path.relative_to(destination).as_posix()
        try:
            info = os.lstat(path)
        except OSError as exc:
            failures.append({"file_class": "restore-output", "item_path": relative, "error": str(exc)})
            continue
        if _is_link_or_reparse(info):
            failures.append({"file_class": "restore-output", "item_path": relative, "error": "Restored output contains a link."})
        elif stat.S_ISDIR(info.st_mode):
            continue
        elif stat.S_ISREG(info.st_mode):
            if path == destination / MANIFEST_NAME:
                continue
            actual.add(relative)
        else:
            failures.append({"file_class": "restore-output", "item_path": relative, "error": "Restored output contains a non-regular entry."})
    for relative in sorted(expected - actual):
        failures.append({"file_class": "restore-output", "item_path": relative, "error": "Restored file structure does not match the selected sample."})
    for relative in sorted(actual - expected):
        failures.append({"file_class": "restore-output", "item_path": relative, "error": "Unexpected file exists in the restored sample."})
    return failures


def _recovery_frequency_policy(
    frequency: str | None,
    now: datetime,
) -> dict[str, object] | None:
    if frequency is None:
        return None

    interval = RECOVERY_FREQUENCIES[frequency]
    previous = _latest_synthetic_recovery_time()
    next_eligible = previous + interval if previous else None
    return {
        "frequency": frequency,
        "interval_seconds": int(interval.total_seconds()),
        "enforced": True,
        "next_eligible_at_utc": next_eligible.isoformat() if next_eligible else None,
        "not_due": next_eligible is not None and now < next_eligible,
    }


def _latest_synthetic_recovery_time() -> datetime | None:
    latest = None
    for path in RECOVERY_EVIDENCE_DIR.glob("recovery-*.json"):
        try:
            result = json.loads(path.read_text(encoding="utf-8"))
            if result.get("fixture", {}).get("synthetic") is not True:
                continue
            if result.get("status") != "passed":
                continue
            started_at = datetime.fromisoformat(result["started_at_utc"])
            if started_at.tzinfo is None:
                continue
        except (OSError, ValueError, TypeError, KeyError, AttributeError):
            continue
        if latest is None or started_at > latest:
            latest = started_at
    return latest


def _record_failure(
    failures: list[dict[str, str]],
    stage: str,
    file_class: str,
    item_path: str | Path,
    error: object,
) -> None:
    failures.append({
        "stage": stage,
        "file_class": file_class,
        "item_path": str(item_path),
        "error": str(error),
    })


def _file_class(path: str | Path) -> str:
    value = Path(path)
    parts = {part.casefold() for part in value.parts}
    if "attachments" in parts:
        return "gmail-attachment"
    if "messages" in parts:
        return "email"
    if "imagens" in parts:
        return "photo"
    if "videos" in parts:
        return "video"
    suffix = value.suffix.lower()
    return {
        ".eml": "email",
        ".jpg": "photo",
        ".jpeg": "photo",
        ".mp4": "video",
        ".zip": "takeout-archive",
        ".mbox": "mailbox",
    }.get(suffix, "indexed-file")


def _relative_item_path(path: Path, vault_root: Path) -> str:
    try:
        return str(path.resolve(strict=False).relative_to(vault_root.resolve(strict=False)))
    except ValueError:
        return path.name


def _selected_sample(plan, vault_root: Path, sample_size: int) -> dict[str, object]:
    items = []
    for item in plan.items:
        items.append({
            "path": _relative_item_path(item.source_path, vault_root),
            "file_class": _file_class(item.source_path),
            "size": item.source_size,
            "sha256": item.source_hash,
        })
    return {
        "limit": sample_size,
        "order": "vault index id ascending",
        "count": len(items),
        "items": items,
    }


def _write_fixture_zip(path: Path, marker: str = "synthetic") -> Path:
    message = EmailMessage(policy=email.policy.default)
    message["From"] = "synthetic@example.test"
    message["To"] = "recipient@example.test"
    message["Subject"] = f"Synthetic recovery fixture {marker}"
    message["Date"] = "Tue, 13 Aug 2026 12:00:00 +0000"
    message["Message-ID"] = "<synthetic-recovery@example.test>"
    message.set_content(f"Synthetic recovery body {marker}")
    message.add_attachment(f"synthetic attachment {marker}".encode(), maintype="application", subtype="octet-stream", filename="fixture.bin")
    message.set_boundary("synthetic-recovery-boundary")
    mbox = b"From synthetic@example.test Tue Aug 13 12:00:00 2026\n" + message.as_bytes(policy=email.policy.default)
    entries = {
        "Takeout/Mail/mail.mbox": mbox,
        "Takeout/Google Photos/2026/08/synthetic-photo.jpg": f"synthetic-photo-{marker}".encode(),
        "Takeout/Google Photos/2026/08/synthetic-video.mp4": f"synthetic-video-{marker}".encode(),
    }
    path.parent.mkdir(parents=True, exist_ok=True)
    with ZipFile(path, "w") as archive:
        for name, data in entries.items():
            archive.writestr(name, data)
    return path


def _restore_matches_index(
    p,
    destination: Path,
    *,
    hash_file: Callable[[Path], str] = sha256_file,
) -> bool:
    return not _restore_match_failures(p, destination, hash_file=hash_file)


def _restore_match_failures(
    p,
    destination: Path,
    *,
    source_paths: set[Path] | None = None,
    hash_file: Callable[[Path], str] = sha256_file,
) -> list[dict[str, str]]:
    with db.connect(p.db) as conn:
        rows = conn.execute("SELECT path,sha256,size FROM files ORDER BY id").fetchall()
    if source_paths is not None:
        selected = {str(path.resolve(strict=False)) for path in source_paths}
        rows = [row for row in rows if str(Path(row["path"]).resolve(strict=False)) in selected]
    try:
        vault_root = _canonical_existing_path(p.root / "vault")
    except (OSError, RuntimeError):
        return [{"file_class": "vault-index", "item_path": "vault", "error": "Vault storage root could not be resolved."}]
    failures: list[dict[str, str]] = []
    for row in rows:
        try:
            source = _canonical_existing_path(Path(row["path"]))
            relative = source.relative_to(vault_root)
        except (OSError, RuntimeError, ValueError):
            failures.append({
                "file_class": _file_class(row["path"]),
                "item_path": Path(row["path"]).name,
                "error": "Indexed source is outside or missing from the synthetic vault.",
            })
            continue
        target = destination / relative
        if not target.is_file():
            failures.append({"file_class": _file_class(source), "item_path": str(relative), "error": "Restored file is missing."})
        elif target.stat().st_size != int(row["size"] or 0):
            failures.append({"file_class": _file_class(source), "item_path": str(relative), "error": "Restored file size does not match the index."})
        elif hash_file(target) != row["sha256"]:
            failures.append({"file_class": _file_class(source), "item_path": str(relative), "error": "Restored file SHA-256 does not match the index."})
    if not rows:
        failures.append({"file_class": "vault-index", "item_path": "vault-index", "error": "No indexed files were restored."})
    return failures


def _canonical_existing_path(path: Path) -> Path:
    """Resolve a real path and normalize Windows 8.3 aliases before containment checks."""
    resolved = path.resolve(strict=True)
    if os.name != "nt":
        return resolved

    get_long_path_name = ctypes.WinDLL("kernel32", use_last_error=True).GetLongPathNameW
    get_long_path_name.argtypes = [ctypes.c_wchar_p, ctypes.POINTER(ctypes.c_wchar), ctypes.c_uint32]
    get_long_path_name.restype = ctypes.c_uint32
    value = str(resolved)
    buffer_size = 260
    for _ in range(8):
        buffer = ctypes.create_unicode_buffer(buffer_size)
        copied = get_long_path_name(value, buffer, buffer_size)
        if copied == 0:
            raise ctypes.WinError(ctypes.get_last_error())
        if copied < buffer_size:
            return Path(buffer.value)
        buffer_size = copied + 1
    raise OSError("Windows returned an overlong path while resolving a recovery fixture")
