"""Exercise LocalVault backup and restore-drill commands on generated data."""

from __future__ import annotations

import hashlib
import json
import shutil
import subprocess
import sys
from pathlib import Path
from zipfile import ZipFile

from fixture_data import FIXTURE_LABEL, fingerprint


def _run_cli(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["localvault", *args], capture_output=True, text=True, check=False)


def _safe_output(result: subprocess.CompletedProcess[str], vault_root: Path, source_root: Path) -> str:
    return (result.stdout + result.stderr).replace(str(vault_root), "<generated-vault>").replace(
        str(source_root), "<generated-source>"
    ).strip()


def _digest(value: object) -> str:
    return hashlib.sha256(
        json.dumps(value, sort_keys=True, separators=(",", ":")).encode("utf-8")
    ).hexdigest()


def main() -> None:
    source_root = Path("/e2e/source")
    vault_root = Path("/e2e/workspace/vault")
    archive_path = source_root / "generated-synthetic-takeout.zip"
    assert source_root.is_dir() and archive_path.is_file(), "generated source fixture is missing"
    assert list(source_root.iterdir()) == [archive_path], "source fixture tree contains unexpected entries"
    source_before = fingerprint(source_root)
    with ZipFile(archive_path) as archive:
        names = set(archive.namelist())
        expected_photo_data = {
            name: archive.read(name)
            for name in names
            if name.endswith(".png")
        }
        assert len(expected_photo_data) == 2
        assert FIXTURE_LABEL.encode() in archive.read("Takeout/Mail/mail.mbox")

    initialized = _run_cli("init", "--root", str(vault_root))
    assert initialized.returncode == 0, f"LocalVault init failed: {_safe_output(initialized, vault_root, source_root)}"
    config_path = vault_root / "config" / "config.yaml"
    config_path.write_text(
        "\n".join(
            (
                f'vault_root: "{vault_root}"',
                "gmail:",
                "  api_enabled: false",
                "source_sync:",
                "  enabled: true",
                "  google_takeout_sources: []",
                "safety:",
                "  minimum_free_gb: 0",
                "  never_delete_sources: true",
                "",
            )
        ),
        encoding="utf-8",
    )
    takeout_inbox = vault_root / "inbox" / "google_takeout"
    takeout_inbox.mkdir(parents=True, exist_ok=True)
    shutil.copy2(archive_path, takeout_inbox / archive_path.name)

    backup = _run_cli("daily-backup", "--root", str(vault_root))
    assert backup.returncode == 0, f"LocalVault daily-backup failed: {_safe_output(backup, vault_root, source_root)}"
    from localvault import db, recovery
    from localvault.backup_manifest import manifest_object_ids, verify_manifest

    db_path = vault_root / "db" / "localvault.sqlite"
    with db.connect(db_path) as conn:
        backup_run = conn.execute(
            "SELECT id,status,imported_count,failed_count,warnings FROM backup_runs WHERE mode='daily_backup' ORDER BY id DESC LIMIT 1"
        ).fetchone()
        assert backup_run is not None, f"daily-backup did not record a run: {_safe_output(backup, vault_root, source_root)}"
        run_id = int(backup_run["id"])
        backup_status = str(backup_run["status"])
        backup_warnings = json.loads(backup_run["warnings"] or "[]")
        backup_imported = int(backup_run["imported_count"])
        backup_failed = int(backup_run["failed_count"])
        catalog = conn.execute("SELECT id,path,sha256,size,media_type FROM files ORDER BY id").fetchall()
        photos = conn.execute(
            "SELECT filename,path,original_path,google_metadata_date,width,height,album,sha256 FROM photo_items ORDER BY id"
        ).fetchall()
        messages = conn.execute(
            "SELECT subject,sender,recipients,labels,source,raw_sha256,eml_path FROM gmail_messages ORDER BY message_id_header"
        ).fetchall()
        attachments = conn.execute(
            "SELECT filename,path,sha256,size,mime_type FROM gmail_attachments ORDER BY filename,sha256"
        ).fetchall()

    catalog_ids = {int(row["id"]) for row in catalog}
    assert backup_imported > 0 and backup_failed == 0, (
        f"daily-backup did not import generated data cleanly: {_safe_output(backup, vault_root, source_root)}"
    )
    if backup_status == "ok":
        assert not backup_warnings, "successful daily backup unexpectedly recorded warnings"
        manifest = verify_manifest(db_path, vault_root, run_id)
        assert manifest["status"] == "ok", "daily backup manifest verification failed"
        object_ids = manifest_object_ids(db_path, run_id, manifest["sha256"])
        assert catalog_ids == object_ids and catalog_ids, "backup manifest does not cover the non-empty catalog"
    else:
        assert backup_status == "warning" and backup_warnings == ["Gmail API disabled in config.yaml."], (
            f"daily-backup recorded unexpected warnings or failures: {_safe_output(backup, vault_root, source_root)}"
        )
        manifest = None
        object_ids = catalog_ids
    assert object_ids, "daily backup did not create a non-empty generated catalog"

    assert len(photos) == 2, "generated photos were not both ingested"
    assert {Path(row["original_path"]).name for row in photos} == {"shared-image.png"}
    assert {Path(row["original_path"]).parent.name for row in photos} == {"Nested", "Album-Red"}
    assert {row["album"] for row in photos} == {"Nested", "Album-Red"}
    assert all(row["width"] == 2 and row["height"] == 2 for row in photos)
    assert {row["google_metadata_date"] for row in photos} == {
        "2026-08-13T12:00:00+00:00",
        "2026-08-13T12:01:00+00:00",
    }
    photo_contents = {row["sha256"]: Path(row["path"]).read_bytes() for row in photos}
    assert photo_contents == {
        hashlib.sha256(content).hexdigest(): content for content in expected_photo_data.values()
    }, "restored photo records do not match generated archive content"

    assert len(messages) == 2 and all(row["source"] == "gmail_takeout" for row in messages)
    assert {row["subject"] for row in messages} == {
        "Synthetic fixture message one",
        "Synthetic fixture message two",
    }
    assert {row["sender"] for row in messages} == {"synthetic@example.test"}
    assert {row["labels"] for row in messages} == {"SYNTHETIC-FIXTURE/Inbox"}
    for row in messages:
        raw = Path(row["eml_path"]).read_bytes()
        assert hashlib.sha256(raw).hexdigest() == row["raw_sha256"]
        assert b"SYNTHETIC FIXTURE" in raw

    expected_attachments = {
        "duplicate.txt": {
            b"deterministic text attachment one\n",
            b"deterministic text attachment two\n",
        },
        "duplicate.bin": {
            bytes((0, 1, 2, 3, 127, 128, 254, 255)),
            bytes((255, 254, 253, 252, 128, 127, 3, 2, 1, 0)),
        },
    }
    attachment_contents: dict[str, set[bytes]] = {name: set() for name in expected_attachments}
    for row in attachments:
        content = Path(row["path"]).read_bytes()
        assert len(content) == row["size"]
        assert hashlib.sha256(content).hexdigest() == row["sha256"]
        assert row["mime_type"] in {"text/plain", "application/octet-stream"}
        attachment_contents[row["filename"]].add(content)
    assert attachment_contents == expected_attachments, "generated attachment records or content changed"

    source_backup_before = fingerprint(vault_root / "vault")
    catalog_before = [
        (int(row["id"]), str(row["path"]), str(row["sha256"]), int(row["size"])) for row in catalog
    ]
    drill_result = recovery.run_restore_drill(
        vault_root,
        sample_size=100,
        max_bytes=64 * 1024 * 1024,
        synthetic=True,
        backup_run_id=run_id if manifest is not None else None,
    )
    if drill_result["status"] != "passed":
        details = json.dumps(drill_result.get("failures", []), sort_keys=True).replace(
            str(vault_root), "<generated-vault>"
        )
        raise AssertionError(f"generated backup restore drill failed: {details}")
    drill = recovery.latest_restore_drill(vault_root)
    assert drill is not None and drill["status"] == "passed", "restore drill result was not durably recorded"
    assert drill["evidence"]["run_id"] == drill_result["evidence"]["run_id"]
    assert drill["fixture"] == {"synthetic": True, "temporary": True, "bounded": True, "real_backup": False}
    assert drill["evidence"]["synthetic"] is True and drill["evidence"]["persisted"] is True
    if manifest is not None:
        assert drill["evidence"]["backup_manifest"]["status"] == "verified"
        assert drill["evidence"]["backup_manifest"]["run_id"] == run_id
    else:
        assert drill["evidence"]["backup_manifest"] == {"status": "unlinked"}
    selected = drill["selected_sample"]["items"]
    selected_count = int(drill["selected_sample"]["count"])
    copied_count = int(drill["restore"]["copied"])
    verified_count = int(drill["stages"]["verification"]["checked"])
    assert selected_count == copied_count == verified_count == len(selected) == len(object_ids) > 0
    assert drill["restore"]["selected"] == selected_count
    assert all(drill["stages"][name]["status"] == "passed" for name in ("preflight", "restore", "verification", "cleanup"))
    assert drill["stages"]["cleanup"]["temporary_data_removed"] is True

    catalog_by_path = {
        Path(row["path"]).relative_to(vault_root / "vault").as_posix(): row for row in catalog
    }
    selected_by_path = {item["path"]: item for item in selected}
    assert set(selected_by_path) == set(catalog_by_path), "restored structure differs from the sealed backup catalog"
    for relative, item in selected_by_path.items():
        row = catalog_by_path[relative]
        restored_bytes = (vault_root / "vault" / relative).read_bytes()
        assert item["sha256"] == row["sha256"] == hashlib.sha256(restored_bytes).hexdigest()
        assert item["size"] == row["size"] == len(restored_bytes)

    source_after = fingerprint(source_root)
    assert source_after == source_before, "protected generated source changed during backup or restore"
    source_backup_after = fingerprint(vault_root / "vault")
    assert source_backup_after == source_backup_before, "restore drill changed its source backup"
    if manifest is not None:
        manifest_after = verify_manifest(db_path, vault_root, run_id, manifest["sha256"])
        assert manifest_after["status"] == "ok", "restore drill changed the source backup manifest"
    with db.connect(db_path) as conn:
        catalog_after = conn.execute("SELECT id,path,sha256,size FROM files ORDER BY id").fetchall()
        backup_after = conn.execute(
            "SELECT id,status,imported_count,failed_count,warnings FROM backup_runs WHERE id=?", (run_id,)
        ).fetchone()
    catalog_after = [
        (int(row["id"]), str(row["path"]), str(row["sha256"]), int(row["size"])) for row in catalog_after
    ]
    assert catalog_after == catalog_before, "restore drill changed the source backup catalog"
    assert backup_after is not None and tuple(backup_after) == (
        run_id, backup_status, backup_imported, backup_failed, backup_run["warnings"]
    )

    print(
        json.dumps(
            {
                "provenance": "generated synthetic test data only; no owner data or credentials",
                "commands": {
                    "backup": "localvault daily-backup --root <generated-vault>",
                    "restore_drill": (
                        "localvault.recovery.run_restore_drill(root=<generated-vault>, sample_size=100, "
                        f"max_bytes={64 * 1024 * 1024}, synthetic=True, "
                        f"backup_run_id={run_id if manifest is not None else 'None'})"
                    ),
                },
                "exit_statuses": {
                    "init": initialized.returncode,
                    "backup": backup.returncode,
                    "driver": 0,
                },
                "cli_output": {
                    "init": _safe_output(initialized, vault_root, source_root),
                    "backup": _safe_output(backup, vault_root, source_root),
                },
                "backup": {
                    "status": backup_status,
                    "run_id": run_id,
                    "warnings": backup_warnings,
                    "manifest": manifest["status"] if manifest is not None else "not sealed because Gmail API is disabled",
                    "manifest_sha256": manifest["sha256"] if manifest is not None else None,
                    "catalog_count": len(catalog),
                },
                "restore_drill": {
                    "status": drill["status"],
                    "run_id": drill["evidence"]["run_id"],
                    "persisted": True,
                    "backup_manifest": drill["evidence"]["backup_manifest"]["status"],
                    "selected_count": selected_count,
                    "copied_count": copied_count,
                    "verified_count": verified_count,
                    "hashes_and_structure": "verified",
                    "supported_records": {
                        "photos": len(photos),
                        "gmail_messages": len(messages),
                        "duplicate_name_attachments": len(attachments),
                    },
                    "source_backup_unchanged": True,
                    "temporary_restore_cleanup": "passed",
                    "returned_stage_statuses": {
                        name: stage["status"] for name, stage in drill["stages"].items()
                    },
                },
                "source_fingerprint_sha256": _digest(source_before),
                "source_backup_fingerprint_sha256": _digest(source_backup_before),
            },
            sort_keys=True,
            separators=(",", ":"),
        )
    )


if __name__ == "__main__":
    main()
