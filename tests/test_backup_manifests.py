import hashlib
import json
import os
from pathlib import Path

import pytest
from typer.testing import CliRunner

from localvault import db
from localvault.cli import app, prepare
from localvault.replica import MANIFEST_NAME

runner = CliRunner()


@pytest.fixture
def vault(monkeypatch, tmp_path):
    p = prepare(tmp_path)
    for step in (
        "run_gmail_api", "run_source_sync", "ingest_photos_takeout",
        "ingest_gmail_takeout", "build_duplicate_report",
    ):
        monkeypatch.setattr(f"localvault.cli.{step}", lambda *args, **kwargs: None)
    target = p.photos / "private-person@example.invalid.jpg"
    target.write_bytes(b"fixture")
    with db.connect(p.db) as conn:
        db.upsert_file(conn, sha256=hashlib.sha256(b"fixture").hexdigest(),
                       path=target, size=7, source="private-source")
    return p, target


def _rows(p):
    with db.connect(p.db) as conn:
        return conn.execute("SELECT * FROM backup_manifests ORDER BY run_id").fetchall()


def _backup(p, *args):
    return runner.invoke(app, ["daily-backup", "--root", str(p.root), *args])


def _verify(p, run_id, *args):
    return runner.invoke(app, ["verify-backup-manifest", "--root", str(p.root), str(run_id), *args])


def test_completed_backup_seals_catalog_objects_and_verifies_bytes(vault):
    p, target = vault
    assert _backup(p).exit_code == 0
    row, = _rows(p)
    payload = json.loads(row["payload"])
    assert payload["schema_version"] == 1
    assert payload["operation_id"] == row["run_id"]
    assert payload["operation"] == "daily_backup"
    assert payload["started_at"] and payload["finished_at"]
    assert payload["objects"] == [{
        "id": 1, "logical_path": "objects/1", "size": 7,
        "sha256": hashlib.sha256(b"fixture").hexdigest(),
    }]
    assert row["sha256"] == hashlib.sha256(row["payload"].encode("utf-8")).hexdigest()
    assert "private" not in row["payload"]
    assert str(p.root) not in row["payload"]
    verified = _verify(p, row["run_id"], "--sha256", row["sha256"])
    assert verified.exit_code == 0
    evidence = json.loads(verified.output)
    assert (evidence["run_id"], evidence["schema_version"], evidence["sha256"]) == (
        row["run_id"], 1, row["sha256"],
    )

    target.write_bytes(b"changed")
    mismatch = _verify(p, row["run_id"])
    assert mismatch.exit_code == 1
    assert json.loads(mismatch.output)["mismatches"] == [{"id": 1, "reason": "sha256_mismatch"}]
    target.unlink()
    missing = _verify(p, row["run_id"])
    assert missing.exit_code == 1
    assert json.loads(missing.output)["mismatches"] == [{"id": 1, "reason": "missing"}]


def test_replica_manifest_does_not_suppress_daily_backup_capture_or_verification(vault, monkeypatch):
    from localvault import cli

    p, target = vault
    relative = target.relative_to(p.root).as_posix()
    (p.root / MANIFEST_NAME).write_text(json.dumps({
        "schema": 1,
        "status": "completed",
        "items": [{
            "path": relative,
            "size": target.stat().st_size,
            "sha256": hashlib.sha256(target.read_bytes()).hexdigest(),
        }],
    }), encoding="utf-8")

    verified_reports = []
    verify = cli.verify_vault

    def capture_report(*args, **kwargs):
        result = verify(*args, **kwargs)
        verified_reports.append(args[1])
        return result

    monkeypatch.setattr(cli, "verify_vault", capture_report)

    backup = _backup(p)

    assert backup.exit_code == 0, backup.output
    report, = verified_reports
    replica_evidence = getattr(report, "manifest_evidence", None)
    assert replica_evidence is not None
    assert replica_evidence["status"] == "verified"
    assert report._manifest_objects is not None
    row, = _rows(p)
    verified_backup = _verify(p, row["run_id"])
    assert verified_backup.exit_code == 0, verified_backup.output
    assert json.loads(verified_backup.output)["status"] == "ok"


@pytest.mark.parametrize("status", ["dry", "warning", "failed"])
def test_partial_dry_or_failed_backup_never_sealed(vault, monkeypatch, status):
    p, _ = vault
    if status != "dry":
        def incomplete(_p, report, **kwargs):
            if status == "warning":
                report.warn("fixture warning")
            else:
                raise RuntimeError("fixture failure")
        monkeypatch.setattr("localvault.cli.run_gmail_api", incomplete)
    _backup(p, *(["--dry-run"] if status == "dry" else []))
    assert _rows(p) == []


def test_manifest_tampering_and_unsupported_version_are_reported(vault):
    p, _ = vault
    assert _backup(p).exit_code == 0
    row, = _rows(p)
    with db.connect(p.db) as conn:
        conn.execute("UPDATE backup_manifests SET payload=payload || ' ' WHERE run_id=?", (row["run_id"],))
    assert json.loads(_verify(p, row["run_id"]).output)["error"] == "manifest_digest_mismatch"

    payload = json.loads(row["payload"])
    payload["schema_version"] = 2
    serialized = json.dumps(payload, ensure_ascii=True, sort_keys=True, separators=(",", ":"))
    with db.connect(p.db) as conn:
        conn.execute("UPDATE backup_manifests SET payload=?,sha256=? WHERE run_id=?",
                     (serialized, hashlib.sha256(serialized.encode("utf-8")).hexdigest(), row["run_id"]))
    assert json.loads(_verify(p, row["run_id"]).output)["error"] == "unsupported_manifest_version"
    assert json.loads(_verify(p, row["run_id"], "--sha256", row["sha256"]).output)["error"] == "manifest_digest_mismatch"


def test_independent_digest_rejects_a_locally_rehashed_manifest(vault):
    p, _ = vault
    assert _backup(p).exit_code == 0
    row, = _rows(p)
    trusted_digest = row["sha256"]

    rewritten = json.loads(row["payload"])
    rewritten["finished_at"] += "-rewritten"
    payload = json.dumps(rewritten, ensure_ascii=True, sort_keys=True, separators=(",", ":"))
    replacement_digest = hashlib.sha256(payload.encode("utf-8")).hexdigest()
    assert replacement_digest != trusted_digest
    with db.connect(p.db) as conn:
        conn.execute("UPDATE backup_manifests SET payload=?,sha256=? WHERE run_id=?",
                     (payload, replacement_digest, row["run_id"]))

    unpinned = _verify(p, row["run_id"])
    assert unpinned.exit_code == 0
    assert json.loads(unpinned.output)["sha256"] == replacement_digest

    pinned = _verify(p, row["run_id"], "--sha256", trusted_digest)
    assert pinned.exit_code == 1
    assert json.loads(pinned.output)["error"] == "manifest_digest_mismatch"


def test_success_includes_cataloged_source_sync_objects_without_exporting_names(vault):
    p, _ = vault
    target = p.google_takeout_inbox / "synthetic-private-archive.zip"
    target.write_bytes(b"opaque fixture, not an archive")
    with db.connect(p.db) as conn:
        db.upsert_file(conn, sha256=hashlib.sha256(target.read_bytes()).hexdigest(),
                       path=target, size=target.stat().st_size, source="source_sync_google_takeout")
    assert _backup(p).exit_code == 0
    row, = _rows(p)
    assert "private-archive" not in row["payload"]
    assert [item["id"] for item in json.loads(row["payload"])["objects"]] == [1, 2]
    assert _verify(p, row["run_id"]).exit_code == 0


def test_verifier_reports_catalog_removal_and_rejects_unmanaged_path(vault):
    p, target = vault
    assert _backup(p).exit_code == 0
    row, = _rows(p)
    unmanaged = p.root / "not-a-catalog-storage-root.bin"
    unmanaged.write_bytes(target.read_bytes())
    with db.connect(p.db) as conn:
        conn.execute("UPDATE files SET path=? WHERE id=1", (str(unmanaged),))
    assert json.loads(_verify(p, row["run_id"]).output)["mismatches"] == [{"id": 1, "reason": "unsafe_or_unreadable"}]
    with db.connect(p.db) as conn:
        conn.execute("DELETE FROM files WHERE id=1")
    assert json.loads(_verify(p, row["run_id"]).output)["mismatches"] == [{"id": 1, "reason": "catalog_object_missing"}]


def test_catalog_change_after_full_verification_cannot_seal_incomplete_set(vault, monkeypatch):
    from localvault.verify import verify_vault

    p, _ = vault

    def verify_then_add(_p, report, **kwargs):
        verify_vault(_p, report, **kwargs)
        target = _p.photos / "new-fixture.bin"
        target.write_bytes(b"new")
        with db.connect(_p.db) as conn:
            db.upsert_file(conn, sha256=hashlib.sha256(b"new").hexdigest(), path=target, size=3)

    monkeypatch.setattr("localvault.cli.verify_vault", verify_then_add)
    result = _backup(p)
    assert "Status: warning" in result.output
    assert _rows(p) == []


@pytest.mark.parametrize(("column", "replacement", "reason"), [
    ("sha256", "0" * 64, "catalog_sha256_mismatch"),
    ("size", 99, "catalog_size_mismatch"),
])
def test_verify_rejects_catalog_drift(vault, column, replacement, reason):
    p, _ = vault
    assert _backup(p).exit_code == 0
    row, = _rows(p)
    with db.connect(p.db) as conn:
        conn.execute(f"UPDATE files SET {column}=? WHERE id=1", (replacement,))
    result = _verify(p, row["run_id"])
    assert result.exit_code == 1
    assert json.loads(result.output)["mismatches"] == [{"id": 1, "reason": reason}]


@pytest.mark.parametrize("change", ["catalog", "manifest", "unrelated"])
def test_verifier_rechecks_evidence_after_reading_objects(vault, monkeypatch, change):
    from localvault import backup_manifest

    p, _ = vault
    assert _backup(p).exit_code == 0
    row, = _rows(p)
    original = backup_manifest.observe_object

    def observe_and_change(*args):
        result = original(*args)
        with db.connect(p.db) as conn:
            if change == "catalog":
                conn.execute("UPDATE files SET size=99 WHERE id=1")
            elif change == "manifest":
                conn.execute("DELETE FROM backup_manifests WHERE run_id=?", (row["run_id"],))
            else:
                db.upsert_file(conn, sha256="0" * 64, path=p.photos / "new-fixture.bin", size=1)
        return result

    monkeypatch.setattr(backup_manifest, "observe_object", observe_and_change)
    result = _verify(p, row["run_id"])
    evidence = json.loads(result.output)
    if change == "unrelated":
        assert result.exit_code == 0 and evidence["objects"] == 1
    else:
        assert result.exit_code == 1 and evidence["status"] == "failed"
        assert evidence["error"] == f"{change}_changed_during_verification"


def test_backup_refuses_to_seal_an_object_with_wrong_catalog_size(vault):
    p, _ = vault
    with db.connect(p.db) as conn:
        conn.execute("UPDATE files SET size=99 WHERE id=1")
    assert "Status: warning" in _backup(p).output
    assert _rows(p) == []


def test_observation_consumes_an_opened_handle_not_the_catalog_path(vault, monkeypatch):
    from localvault.backup_manifest import observe_object

    p, target = vault
    original = Path.open

    def reject_second_path_lookup(path, *args, **kwargs):
        assert path != target, "must not reopen the object by absolute pathname"
        return original(path, *args, **kwargs)

    monkeypatch.setattr(Path, "open", reject_second_path_lookup)
    result = observe_object(p.root, target, 1, None)
    assert result.size == 7
    assert result.sha256 == hashlib.sha256(b"fixture").hexdigest()


def test_observation_rejects_linked_directory(vault):
    from localvault.backup_manifest import observe_object

    p, _ = vault
    outside = p.root / "outside"
    outside.mkdir()
    (outside / "file.bin").write_bytes(b"outside fixture")
    link = p.photos / "fixture-link"
    if os.name == "nt":
        import _winapi
        _winapi.CreateJunction(str(outside), str(link))
    else:
        link.symlink_to(outside, target_is_directory=True)
    with pytest.raises((OSError, ValueError)):
        observe_object(p.root, link / "file.bin", 1, None)
