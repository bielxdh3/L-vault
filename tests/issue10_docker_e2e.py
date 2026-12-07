from __future__ import annotations

import email.message
import hashlib
import json
import mailbox
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import zipfile
from datetime import datetime
from pathlib import Path
from typing import Any

from PIL import Image
import yaml


EVIDENCE_DIR = Path("/evidence")
VAULT = Path("/data/vault")
GOLDEN = Path("/control/pristine-vault")
CUSTODY_PIN = Path("/custody/issue10-independent-pin.json")
PIN_FIELDS = ("run_id", "schema_version", "sha256")
HEAD_SHA = os.environ.get("ISSUE10_HEAD_SHA", "")
RUN_COMMAND = os.environ.get("ISSUE10_RUN_COMMAND", "")
PROJECT_NAME = os.environ.get("ISSUE10_PROJECT_NAME", "")


def sanitized_cli_result(exit_code: int, payload: dict[str, Any]) -> dict[str, Any]:
    """Keep only path-free identity and actionable verifier fields."""
    result: dict[str, Any] = {"exit_code": exit_code}
    for key in ("status", "run_id", "schema_version", "sha256", "error"):
        if key in payload:
            result[key] = payload[key]
    if isinstance(payload.get("mismatches"), list):
        result["mismatches"] = [
            {key: mismatch[key] for key in ("id", "reason") if key in mismatch}
            for mismatch in payload["mismatches"]
            if isinstance(mismatch, dict)
        ]
    if isinstance(payload.get("backup_manifest"), dict):
        manifest = payload["backup_manifest"]
        result["backup_manifest"] = {
            key: manifest[key]
            for key in ("status", "run_id", "schema_version", "sha256")
            if key in manifest
        }
    for key in ("selected_count", "copied_count", "verified_count", "evidence_persisted"):
        if key in payload:
            result[key] = payload[key]
    if isinstance(payload.get("stages"), dict):
        result["stages"] = {
            name: stage
            for name, stage in payload["stages"].items()
            if isinstance(name, str) and isinstance(stage, str)
        }
    if isinstance(payload.get("failures"), list):
        result["failures"] = [
            {key: failure[key] for key in ("stage", "file_class") if key in failure}
            for failure in payload["failures"]
            if isinstance(failure, dict)
        ]
    return result


def run_cli(label: str, args: list[str], *, expected_exit: int, json_output: bool) -> dict[str, Any]:
    argv = [sys.executable, "-m", "localvault", *args]
    completed = subprocess.run(
        argv,
        check=False,
        capture_output=True,
        text=True,
    )
    payload: dict[str, Any] = {}
    if json_output and completed.stdout.strip():
        try:
            decoded = json.loads(completed.stdout)
            if isinstance(decoded, dict):
                payload = decoded
        except json.JSONDecodeError:
            payload = {}
    summary = {
        "label": label,
        "expected_exit_code": expected_exit,
        "exit_code": completed.returncode,
        "sanitized_output": sanitized_cli_result(completed.returncode, payload) if json_output else sanitized_text_output(completed.stdout),
    }
    if label == "daily-backup" and completed.returncode != expected_exit:
        report_errors = daily_backup_report_errors()
        if report_errors:
            summary["report_errors"] = report_errors
    sanitized_stderr = sanitized_error_text(completed.stderr)
    if sanitized_stderr is not None:
        summary["sanitized_stderr"] = sanitized_stderr
    COMMANDS.append(summary)
    if completed.returncode != expected_exit:
        raise HarnessFailure(f"{label} returned an unexpected exit code")
    if json_output and not payload:
        raise HarnessFailure(f"{label} did not return a JSON object")
    return payload


def sanitized_text_output(output: str) -> dict[str, Any]:
    """Keep actual summary fields while dropping report and filesystem paths."""
    result: dict[str, Any] = {}
    for line in output.splitlines():
        key, separator, value = line.partition(": ")
        if not separator:
            if line.startswith("LocalVault initialized at "):
                result["initialized"] = True
            continue
        if key == "Status":
            result["status"] = value
        elif key == "Imported/indexed":
            result["imported_indexed"] = int(value)
        elif key == "Skipped duplicates":
            result["skipped_duplicates"] = int(value)
        elif key == "Failed":
            result["failed"] = int(value)
        elif key == "Storage added/indexed":
            result["storage_added_indexed"] = value
        elif key == "Report":
            result["report_written"] = True
    return result


class HarnessFailure(RuntimeError):
    pass


COMMANDS: list[dict[str, Any]] = []


def sanitized_error_text(output: str) -> str | None:
    """Keep the final useful error line while removing paths and private identifiers."""
    lines = [line.strip() for line in output.splitlines() if line.strip()]
    if not lines:
        return None
    useful = next(
        (
            line
            for line in reversed(lines)
            if not line.startswith(("Traceback", 'File "', "During handling", "The above exception"))
        ),
        lines[-1],
    )
    useful = re.sub(r"(?<![A-Za-z0-9])(?:[A-Za-z]:[\\/]|/(?:[^\s/:]+/)+)[^\s,:;]*", "<path>", useful)
    useful = re.sub(r"\b[\w.+-]+@[\w.-]+\.[A-Za-z]{2,}\b", "<email>", useful)
    useful = re.sub(
        r"(?i)\b(token|api[_ -]?key|secret|password)\b(\s*[:=]\s*)\S+",
        r"\1\2<redacted>",
        useful,
    )
    return re.sub(r"\s+", " ", useful)[:240]


def daily_backup_report_errors() -> list[str]:
    report_paths = sorted((VAULT / "reports").glob("*_localvault_daily_backup.json"), reverse=True)
    for report_path in report_paths[:1]:
        try:
            report = json.loads(report_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            continue
        errors = report.get("errors") if isinstance(report, dict) else None
        if not isinstance(errors, list):
            continue
        sanitized = [
            message
            for item in errors[:5]
            if isinstance(item, dict)
            and isinstance(item.get("error"), str)
            and (message := sanitized_error_text(item["error"])) is not None
        ]
        if sanitized:
            return sanitized
    return []


def create_corpus() -> Path:
    takeout = VAULT / "inbox" / "google_takeout" / "synthetic-takeout.zip"
    takeout.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="issue10-mbox-") as scratch:
        mbox_path = Path(scratch) / "mail.mbox"
        box = mailbox.mbox(mbox_path)
        for index, (subject, body) in enumerate(
            (
                ("Synthetic itinerary", "Generated fixture: an itinerary for a fictional trip."),
                ("Synthetic receipt", "Generated fixture: a sample purchase receipt; no real data."),
            ),
            start=1,
        ):
            message = email.message.EmailMessage()
            message["From"] = f"sample.sender{index}@example.invalid"
            message["To"] = "sample.owner@example.invalid"
            message["Date"] = f"Mon, 0{index} Jul 2024 10:00:00 +0000"
            message["Message-ID"] = f"<issue10-synthetic-{index}@example.invalid>"
            message["Subject"] = subject
            message.set_content(body)
            message.add_attachment(
                f"Generated fixture attachment {index}.\n".encode("utf-8"),
                maintype="text",
                subtype="plain",
                filename=f"synthetic-note-{index}.txt",
            )
            box.add(message)
        box.flush()
        box.close()
        with zipfile.ZipFile(takeout, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            archive.write(mbox_path, "Takeout/Mail/All mail.mbox")
            for index, (folder, date, color) in enumerate(
                (
                    ("Coastal Weekend", "2024-07-12T13:30:00Z", (46, 128, 177)),
                    ("Coastal Weekend", "2024-07-13T09:15:00Z", (226, 171, 92)),
                    ("City Walk", "2024-09-04T16:45:00Z", (96, 149, 104)),
                ),
                start=1,
            ):
                name = f"IMG_2024{index:04d}.jpg"
                image_path = Path(scratch) / name
                image = Image.new("RGB", (1280, 960), color)
                image.save(image_path, format="JPEG", quality=86, optimize=True)
                relative = f"Takeout/Google Photos/{folder}/{name}"
                archive.write(image_path, relative)
                metadata = {
                    "title": name,
                    "description": "Generated synthetic photo; no owner or private-vault data.",
                    "photoTakenTime": {"timestamp": str(int(datetime.fromisoformat(date.replace("Z", "+00:00")).timestamp())), "formatted": date},
                }
                archive.writestr(relative + ".json", json.dumps(metadata, sort_keys=True))
    return takeout


def initialize_and_capture() -> dict[str, Any]:
    if VAULT.exists():
        shutil.rmtree(VAULT)
    if GOLDEN.exists():
        shutil.rmtree(GOLDEN)
    EVIDENCE_DIR.mkdir(parents=True, exist_ok=True)
    VAULT.parent.mkdir(parents=True, exist_ok=True)

    run_cli("init", ["init", "--root", str(VAULT)], expected_exit=0, json_output=False)
    create_corpus()
    config_path = VAULT / "config" / "config.yaml"
    config = yaml.safe_load(config_path.read_text(encoding="utf-8"))
    config["gmail"]["api_enabled"] = True
    config["source_sync"]["enabled"] = True
    config["source_sync"]["google_takeout_sources"] = []
    config_path.write_text(yaml.safe_dump(config, sort_keys=False), encoding="utf-8")

    run_cli("daily-backup", ["daily-backup", "--root", str(VAULT)], expected_exit=0, json_output=False)
    initial = run_cli(
        "verify-backup-manifest-unpinned",
        ["verify-backup-manifest", "--root", str(VAULT), "1"],
        expected_exit=0,
        json_output=True,
    )
    assert initial.get("status") == "ok"
    identity = {key: initial[key] for key in PIN_FIELDS}
    assert identity["run_id"] == 1
    assert identity["schema_version"] == 1
    assert isinstance(identity["sha256"], str) and len(identity["sha256"]) == 64

    with sqlite3.connect(VAULT / "db" / "localvault.sqlite") as connection:
        object_count = connection.execute("SELECT COUNT(*) FROM files").fetchone()[0]
    assert object_count >= 3

    CUSTODY_PIN.parent.mkdir(parents=True, exist_ok=True)
    CUSTODY_PIN.write_text(
        json.dumps({"provenance": "generated synthetic fixture", **identity}, sort_keys=True, separators=(",", ":")) + "\n",
        encoding="utf-8",
    )
    shutil.copytree(VAULT, GOLDEN)
    capture = {
        "schema": 1,
        "provenance": "generated synthetic corpus; no owner or private-vault data",
        "head_sha": HEAD_SHA,
        "command": RUN_COMMAND,
        "compose_project": PROJECT_NAME,
        "objects_generated": object_count,
        "independent_pin": identity,
        "commands": COMMANDS,
    }
    (EVIDENCE_DIR / "capture.json").write_text(
        json.dumps(capture, sort_keys=True, separators=(",", ":")) + "\n",
        encoding="utf-8",
    )
    print(json.dumps({"phase": "capture", "status": "prepared", "objects_generated": object_count, "head_sha": HEAD_SHA, "compose_project": PROJECT_NAME, **identity}, sort_keys=True, separators=(",", ":")))
    return capture


def reset_vault() -> None:
    if VAULT.exists():
        shutil.rmtree(VAULT)
    shutil.copytree(GOLDEN, VAULT)


def pin_identity(pin: dict[str, Any]) -> dict[str, Any]:
    return {key: pin[key] for key in PIN_FIELDS}


def file_rows() -> list[tuple[int, str]]:
    with sqlite3.connect(VAULT / "db" / "localvault.sqlite") as connection:
        return [(int(row[0]), str(row[1])) for row in connection.execute("SELECT id,path FROM files ORDER BY id")]


def run_pinned_verification(label: str, pin: dict[str, Any], expected_exit: int) -> dict[str, Any]:
    return run_cli(
        label,
        ["verify-backup-manifest", "--root", str(VAULT), str(pin["run_id"]), "--sha256", str(pin["sha256"])],
        expected_exit=expected_exit,
        json_output=True,
    )


def assert_mismatch(result: dict[str, Any], object_id: int, reason: str) -> None:
    assert result.get("status") == "failed"
    assert {"id": object_id, "reason": reason} in result.get("mismatches", [])


def assert_mismatch_one_of(result: dict[str, Any], object_id: int, reasons: set[str]) -> None:
    assert result.get("status") == "failed"
    assert any(
        mismatch.get("id") == object_id and mismatch.get("reason") in reasons
        for mismatch in result.get("mismatches", [])
    )


def mutate_object_without_changing_size(path: Path) -> None:
    original = path.read_bytes()
    if not original:
        raise AssertionError("cannot tamper with an empty synthetic object")
    path.write_bytes(bytes((original[0] ^ 1,)) + original[1:])


def prepare_substitution_copy(source: Path, vault: Path, object_id: int) -> Path:
    destination = vault / "synthetic-substitution" / f"{object_id}.bin"
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.exists():
        raise HarnessFailure("synthetic substitution path already exists")
    shutil.copyfile(source, destination)
    return destination


def verify_and_exercise() -> dict[str, Any]:
    EVIDENCE_DIR.mkdir(parents=True, exist_ok=True)
    capture = json.loads((EVIDENCE_DIR / "capture.json").read_text(encoding="utf-8"))
    pin = json.loads(CUSTODY_PIN.read_text(encoding="utf-8"))
    identity = pin_identity(pin)
    try:
        CUSTODY_PIN.with_name("write-probe").write_text("must be rejected", encoding="utf-8")
    except OSError:
        custody_mount_read_only = True
    else:
        CUSTODY_PIN.with_name("write-probe").unlink(missing_ok=True)
        raise HarnessFailure("custody mount accepted a write during verification")

    if not GOLDEN.is_dir():
        raise HarnessFailure("capture baseline is missing")
    reset_vault()
    good = run_pinned_verification("baseline-manifest-verification", pin, 0)
    assert pin_identity(good) == identity
    assert good.get("status") == "ok"

    plan = run_cli(
        "pinned-restore-plan",
        ["restore-plan", "--root", str(VAULT), "--destination", "/data/restore-plan", "--backup-run-id", str(pin["run_id"])],
        expected_exit=0,
        json_output=True,
    )
    assert plan.get("status") not in {"rejected", "failed"}
    assert pin_identity(plan["backup_manifest"]) == identity

    drill = run_cli(
        "pinned-recovery-drill",
        ["recovery-drill", "--root", str(VAULT), "--sample-size", "5", "--max-bytes", "10485760", "--backup-run-id", str(pin["run_id"])],
        expected_exit=0,
        json_output=True,
    )
    assert drill.get("status") == "passed"
    assert pin_identity(drill["backup_manifest"]) == identity
    assert drill["backup_manifest"].get("status") == "verified"
    assert drill.get("selected_count", 0) > 0
    assert drill.get("selected_count") == drill.get("copied_count") == drill.get("verified_count")
    assert all(value == "passed" for value in drill.get("stages", {}).values())
    assert drill.get("evidence_persisted") is True

    rows = file_rows()
    assert len(rows) >= 2
    first_id, first_path = rows[0]
    second_id, second_path = rows[1]

    reset_vault()
    target = Path(first_path)
    mutate_object_without_changing_size(target)
    modified = run_pinned_verification("object_modified", pin, 1)
    assert_mismatch(modified, first_id, "sha256_mismatch")

    reset_vault()
    Path(first_path).unlink()
    removed = run_pinned_verification("object_removed", pin, 1)
    assert_mismatch(removed, first_id, "missing")

    reset_vault()
    substitute_path = prepare_substitution_copy(Path(second_path), VAULT, first_id)
    with sqlite3.connect(VAULT / "db" / "localvault.sqlite") as connection:
        connection.execute("UPDATE files SET path=? WHERE id=?", (str(substitute_path), first_id))
    substituted = run_pinned_verification("object_substituted", pin, 1)
    assert_mismatch_one_of(substituted, first_id, {"size_mismatch", "sha256_mismatch"})

    reset_vault()
    with sqlite3.connect(VAULT / "db" / "localvault.sqlite") as connection:
        payload, _old_digest = connection.execute(
            "SELECT payload,sha256 FROM backup_manifests WHERE run_id=?", (pin["run_id"],)
        ).fetchone()
        manifest = json.loads(payload)
        manifest["finished_at"] += "-synthetic-rewrite"
        rewritten_payload = json.dumps(manifest, ensure_ascii=True, sort_keys=True, separators=(",", ":"))
        rewritten_digest = hashlib.sha256(rewritten_payload.encode("utf-8")).hexdigest()
        connection.execute(
            "UPDATE backup_manifests SET payload=?,sha256=? WHERE run_id=?",
            (rewritten_payload, rewritten_digest, pin["run_id"]),
        )
    rewritten_unpinned = run_cli(
        "manifest_and_digest_rewritten_unpinned",
        ["verify-backup-manifest", "--root", str(VAULT), str(pin["run_id"])],
        expected_exit=0,
        json_output=True,
    )
    assert rewritten_unpinned.get("status") == "ok"
    assert rewritten_unpinned.get("sha256") == rewritten_digest
    rewritten_pinned = run_pinned_verification("manifest_and_digest_rewritten", pin, 1)
    assert rewritten_pinned.get("error") == "manifest_digest_mismatch"

    reset_vault()
    pristine = run_pinned_verification("pristine_control_final", pin, 0)
    assert pristine.get("status") == "ok"
    assert pin_identity(pristine) == identity
    evidence = {
        "schema": 1,
        "provenance": "generated synthetic corpus; no owner or private-vault data",
        "execution": {
            "command": RUN_COMMAND,
            "head_sha": HEAD_SHA,
            "compose_project": PROJECT_NAME,
        },
        "assertions": [
            "daily-backup generated a sealed manifest from synthetic records",
            "the pristine control passed pinned verification before and after mutation cases",
            "a tampered object copy was rejected by the verification CLI",
            "a rewritten manifest and colocated digest were rejected against the independent pin",
            "restore-plan and recovery-drill referenced the independent manifest identity",
        ],
        "custody_mount_read_only": custody_mount_read_only,
        "independent_pin": identity,
        "pristine_control": sanitized_cli_result(0, pristine),
        "good_baseline": {
            "manifest_verification": sanitized_cli_result(0, good),
            "restore_plan": sanitized_cli_result(0, plan),
            "recovery_drill": sanitized_cli_result(0, drill),
        },
        "bad_cases": [
            {"scenario": "object_modified", **sanitized_cli_result(1, modified)},
            {"scenario": "object_removed", **sanitized_cli_result(1, removed)},
            {"scenario": "object_substituted", **sanitized_cli_result(1, substituted)},
            {"scenario": "manifest_and_digest_rewritten_unpinned", **sanitized_cli_result(0, rewritten_unpinned)},
            {"scenario": "manifest_and_digest_rewritten", **sanitized_cli_result(1, rewritten_pinned)},
        ],
        "commands": capture["commands"] + COMMANDS,
    }
    output = EVIDENCE_DIR / "issue10-docker-e2e.json"
    output.write_text(json.dumps(evidence, sort_keys=True, separators=(",", ":")) + "\n", encoding="utf-8")
    print(json.dumps({"phase": "verify", "status": "passed", "evidence_file": output.name, "head_sha": HEAD_SHA, "compose_project": PROJECT_NAME, "pin": identity, "bad_case_count": len(evidence["bad_cases"])}, sort_keys=True, separators=(",", ":")))
    return evidence


def main() -> int:
    phase = sys.argv[1] if len(sys.argv) > 1 else ""
    try:
        if len(HEAD_SHA) != 40 or any(character not in "0123456789abcdef" for character in HEAD_SHA.lower()):
            raise HarnessFailure("head SHA is invalid")
        if not RUN_COMMAND or not PROJECT_NAME:
            raise HarnessFailure("run metadata is missing")
        if phase == "capture":
            initialize_and_capture()
            return 0
        if phase == "verify":
            verify_and_exercise()
            return 0
        print(json.dumps({"status": "failed", "reason": "invalid_phase"}, separators=(",", ":")))
        return 2
    except (AssertionError, HarnessFailure, OSError, ValueError, sqlite3.Error) as exc:
        reason = str(exc) if isinstance(exc, HarnessFailure) else "harness_assertion_failed"
        failure = {"status": "failed", "reason": reason}
        if COMMANDS:
            failure["commands"] = COMMANDS
        print(json.dumps(failure, sort_keys=True, separators=(",", ":")))
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
