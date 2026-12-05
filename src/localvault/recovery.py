from __future__ import annotations

import ctypes
import email.policy
import json
import os
import tempfile
import uuid
from datetime import datetime, timedelta, timezone
from email.message import EmailMessage
from pathlib import Path
from typing import Callable
from zipfile import ZipFile

from . import db
from .config import ensure_directories
from .gmail_takeout import ingest_gmail_takeout
from .photos import ingest_photos_takeout
from .reports import RunReport
from .restore import MAX_ITEMS, execute_restore, plan_restore
from .utils import atomic_write_text, sha256_file, utc_now
from .verify import verify_vault


RECOVERY_SAMPLE_LIMIT = MAX_ITEMS
RECOVERY_FAILURE_LIMIT = 20
RECOVERY_EVIDENCE_DIR = Path.home() / ".localvault" / "recovery-tests"
RECOVERY_FREQUENCIES = {"daily": timedelta(days=1), "weekly": timedelta(days=7)}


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
