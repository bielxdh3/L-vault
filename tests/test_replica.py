import hashlib
import json
import sqlite3
from pathlib import Path

import pytest
import yaml
from typer.testing import CliRunner

from localvault import db
from localvault.cli import app
from localvault.config import ensure_directories, paths
from localvault.locks import BackupLock
from localvault.replica import (
    MANIFEST_NAME,
    VERIFICATION_CACHE_NAME,
    ReplicaValidationError,
    execute_replica,
    plan_replica,
    replica_status,
    verify_replica_manifest,
)
from localvault.restore import execute_restore, plan_restore
from localvault.reports import RunReport
from localvault.verify import verify_vault


runner = CliRunner()


def test_replica_fresh_incremental_changed_and_db_snapshot(tmp_path: Path):
    p, source = _fixture(tmp_path)
    destination = tmp_path / "replica"

    first = execute_replica(p, plan_replica(p, destination))
    assert first.status == "completed"
    first_manifest_path = first.manifest_path
    first_digest = first.manifest_sha256
    assert (destination / "vault" / "photos" / "one.bin").read_bytes() == b"one"
    assert (destination / "config" / "config.yaml").exists()
    with sqlite3.connect(destination / "db" / "localvault.sqlite") as conn:
        assert conn.execute("SELECT name FROM sqlite_master WHERE type='table' AND name='files'").fetchone()
        assert conn.execute("SELECT COUNT(*) FROM files").fetchone()[0] == 1

    second = execute_replica(p, plan_replica(p, destination))
    assert second.status == "completed"
    assert second.public()["counts"]["skipped"] >= 3
    second_manifest = json.loads((destination / MANIFEST_NAME).read_text(encoding="utf-8"))
    assert first_manifest_path.is_file()
    assert second_manifest["previous_manifest_sha256"] == first_digest
    assert second.manifest_path != first_manifest_path
    source.write_bytes(b"changed")
    third = execute_replica(p, plan_replica(p, destination))
    assert third.public()["counts"]["copied"] >= 1
    assert (destination / "vault" / "photos" / "one.bin").read_bytes() == b"changed"


def test_replica_status_exposes_digest_bound_v2_verification_and_operation_time(tmp_path: Path):
    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    p.config.joinpath("config.yaml").write_text(
        yaml.safe_dump({"safety": {"minimum_free_gb": 0}, "replica": {"destination": str(destination)}}),
        encoding="utf-8",
    )
    execute_replica(p, plan_replica(p, destination))

    pointer = json.loads((destination / MANIFEST_NAME).read_text(encoding="utf-8"))
    manifest_path = destination / pointer["manifest_file"]
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    verification = verify_replica_manifest(destination)
    status = replica_status(p)

    assert status["schema_version"] == 2
    assert status["manifest_sha256"] == hashlib.sha256(manifest_path.read_bytes()).hexdigest()
    assert {key: value for key, value in status["manifest_verification"].items() if key != "verified_at"} == verification
    assert status["manifest_verification"]["verified_at"]
    assert status["manifest_verification"]["manifest_sha256"] == status["manifest_sha256"]
    assert status["manifest_pointer"] == MANIFEST_NAME
    assert status["manifest_path"] == pointer["manifest_file"]
    assert status["manifest"]["operation"]["completed_at"] == manifest["operation"]["completed_at"]
    assert "manifest_verification" not in pointer
    assert (p.config / VERIFICATION_CACHE_NAME).is_file()


def test_replica_status_withholds_v2_manifest_time_when_object_verification_fails(tmp_path: Path):
    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    p.config.joinpath("config.yaml").write_text(
        yaml.safe_dump({"safety": {"minimum_free_gb": 0}, "replica": {"destination": str(destination)}}),
        encoding="utf-8",
    )
    execute_replica(p, plan_replica(p, destination))

    (destination / "vault" / "photos" / "one.bin").write_bytes(b"tampered")

    report = verify_vault(p, RunReport(source="vault", mode="verify_full"))
    status = replica_status(p)

    assert report.failed_count > 0
    assert status["manifest_verification"]["status"] == "mismatch"
    assert status["manifest"] is None


def test_replica_status_uses_digest_bound_verification_without_hashing_objects(monkeypatch, tmp_path: Path):
    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    p.config.joinpath("config.yaml").write_text(
        yaml.safe_dump({"safety": {"minimum_free_gb": 0}, "replica": {"destination": str(destination)}}),
        encoding="utf-8",
    )
    execute_replica(p, plan_replica(p, destination))

    def unexpected_object_hash(_path):
        raise AssertionError("status must not hash replica objects")

    monkeypatch.setattr("localvault.replica.sha256_file", unexpected_object_hash)
    status = replica_status(p)

    assert status["manifest_verification"]["status"] == "verified"
    assert status["manifest_verification"]["manifest_sha256"] == status["manifest_sha256"]
    assert status["manifest_verification"]["mismatches"] == []
    assert status["manifest"]["operation"]["completed_at"]


def test_replica_status_fails_closed_when_cached_evidence_digest_differs(tmp_path: Path):
    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    p.config.joinpath("config.yaml").write_text(
        yaml.safe_dump({"safety": {"minimum_free_gb": 0}, "replica": {"destination": str(destination)}}),
        encoding="utf-8",
    )
    execute_replica(p, plan_replica(p, destination))
    cache_path = p.config / VERIFICATION_CACHE_NAME
    record = json.loads(cache_path.read_text(encoding="utf-8"))
    record["verification"] = {
        "status": "verified",
        "schema_version": 2,
        "manifest_path": record["verification"]["manifest_path"],
        "manifest_sha256": "0" * 64,
        "checked_count": 1,
        "mismatches": [],
    }
    cache_path.write_text(json.dumps(record), encoding="utf-8")

    status = replica_status(p)

    assert status["manifest_verification"]["status"] != "verified"
    assert status["manifest"] is None


@pytest.mark.parametrize("evidence", [None, {"status": "verified", "schema_version": 2, "manifest_path": ".localvault_manifests/fake.json", "manifest_sha256": "0" * 64, "checked_count": 1, "mismatches": ["untrusted"]}])
def test_replica_status_fails_closed_on_missing_or_malformed_cached_evidence(tmp_path: Path, evidence):
    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    p.config.joinpath("config.yaml").write_text(
        yaml.safe_dump({"safety": {"minimum_free_gb": 0}, "replica": {"destination": str(destination)}}),
        encoding="utf-8",
    )
    execute_replica(p, plan_replica(p, destination))
    cache_path = p.config / VERIFICATION_CACHE_NAME
    if evidence is None:
        cache_path.unlink()
    else:
        record = json.loads(cache_path.read_text(encoding="utf-8"))
        record["verification"] = evidence
        cache_path.write_text(json.dumps(record), encoding="utf-8")

    status = replica_status(p)

    assert status["manifest_verification"]["status"] in {"missing", "invalid"}
    assert status["manifest"] is None


def test_replica_status_fails_closed_on_untrusted_verification_time(tmp_path: Path):
    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    p.config.joinpath("config.yaml").write_text(
        yaml.safe_dump({"safety": {"minimum_free_gb": 0}, "replica": {"destination": str(destination)}}),
        encoding="utf-8",
    )
    execute_replica(p, plan_replica(p, destination))
    cache_path = p.config / VERIFICATION_CACHE_NAME
    record = json.loads(cache_path.read_text(encoding="utf-8"))
    record["verified_at"] = "untrusted"
    cache_path.write_text(json.dumps(record), encoding="utf-8")

    status = replica_status(p)

    assert status["manifest_verification"]["status"] == "invalid"
    assert status["manifest"] is None


@pytest.mark.parametrize("dry_run,sample_limit", [(False, 1), (True, None)])
def test_vault_verification_skips_replica_hashes_for_sampled_and_dry_runs(
    monkeypatch, tmp_path: Path, dry_run: bool, sample_limit: int | None,
):
    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    p.config.joinpath("config.yaml").write_text(
        yaml.safe_dump({"safety": {"minimum_free_gb": 0}, "replica": {"destination": str(destination)}}),
        encoding="utf-8",
    )
    execute_replica(p, plan_replica(p, destination))

    def unexpected_object_hash(_path):
        raise AssertionError("sampled and dry-run vault verification must not hash replica objects")

    monkeypatch.setattr("localvault.replica.sha256_file", unexpected_object_hash)
    report = verify_vault(
        p,
        RunReport(source="vault", mode="verify_sample" if sample_limit is not None else "verify_dry_run"),
        dry_run=dry_run,
        sample_limit=sample_limit,
    )

    assert report.manifest_evidence is None
    assert report.imported_count == 1


@pytest.mark.parametrize(
    "cache_operation,error_type",
    [
        ("clear_replica_verification", ReplicaValidationError),
        ("persist_replica_verification", OSError),
    ],
)
def test_vault_verification_continues_when_replica_cache_io_fails(
    monkeypatch, tmp_path: Path, cache_operation: str, error_type: type[Exception],
):
    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    p.config.joinpath("config.yaml").write_text(
        yaml.safe_dump({"safety": {"minimum_free_gb": 0}, "replica": {"destination": str(destination)}}),
        encoding="utf-8",
    )
    execute_replica(p, plan_replica(p, destination))

    def cache_io_failure(*_args, **_kwargs):
        raise error_type("synthetic cache failure")

    monkeypatch.setattr(f"localvault.verify.{cache_operation}", cache_io_failure)
    report = verify_vault(p, RunReport(source="vault", mode="verify_full"))

    assert report.imported_count == 1
    assert report.manifest_evidence["status"] == "verified"
    assert report.failed_count == 0
    assert report.warnings


def test_completed_replica_writes_versioned_manifest_and_detects_object_tampering(tmp_path: Path):
    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"

    result = execute_replica(p, plan_replica(p, destination))

    pointer = json.loads((destination / MANIFEST_NAME).read_text(encoding="utf-8"))
    manifest_path = destination / pointer["manifest_file"]
    assert result.manifest_path == manifest_path
    assert pointer["schema"] == 2
    assert pointer["manifest_sha256"] == hashlib.sha256(manifest_path.read_bytes()).hexdigest()
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    assert manifest["schema_version"] == 2
    assert manifest["operation"]["type"] == "replica"
    assert manifest["operation"]["source_type"] == "localvault_vault"
    assert manifest["operation"]["started_at"] <= manifest["operation"]["completed_at"]
    assert manifest["previous_manifest_sha256"] is None
    assert all({"object_id", "path", "size", "sha256", "source_type"} <= item.keys() for item in manifest["items"])
    assert b'"one"' not in manifest_path.read_bytes()

    before = verify_replica_manifest(destination)
    assert before["status"] == "verified"
    assert before["schema_version"] == 2
    assert before["manifest_sha256"] == pointer["manifest_sha256"]
    assert before["mismatches"] == []

    target = destination / "vault" / "photos" / "one.bin"
    target.write_bytes(b"substituted")
    first = verify_replica_manifest(destination)
    second = verify_replica_manifest(destination)
    assert first["status"] == "mismatch"
    assert first["mismatches"] == second["mismatches"] == [
        {
            "code": "sha256_mismatch",
            "path": "vault/photos/one.bin",
            "expected": hashlib.sha256(b"one").hexdigest(),
            "actual": hashlib.sha256(b"substituted").hexdigest(),
        },
        {"code": "size_mismatch", "path": "vault/photos/one.bin", "expected": "3", "actual": "11"},
    ]

    target.unlink()
    missing = verify_replica_manifest(destination)
    assert missing["status"] == "mismatch"
    assert missing["mismatches"] == [{"code": "missing_or_unsafe", "path": "vault/photos/one.bin"}]


def test_replica_manifest_verification_does_not_read_sqlite_catalog(monkeypatch, tmp_path: Path):
    from localvault.config import paths

    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    execute_replica(p, plan_replica(p, destination))
    monkeypatch.setattr("localvault.verify.db.connect", lambda *_: (_ for _ in ()).throw(AssertionError("SQLite catalog used")))

    report = verify_vault(paths(destination), RunReport(source="vault", mode="verify_full"))

    assert report.imported_count >= 3
    assert report.manifest_evidence["status"] == "verified"
    assert report.manifest_evidence["manifest_sha256"] == json.loads((destination / MANIFEST_NAME).read_text(encoding="utf-8"))["manifest_sha256"]


def test_schema_one_replica_manifest_remains_verifiable(tmp_path: Path):
    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    execute_replica(p, plan_replica(p, destination))
    current = json.loads((destination / MANIFEST_NAME).read_text(encoding="utf-8"))
    legacy = {
        "schema": 1,
        "status": "completed",
        "source": "vault",
        "destination": str(destination),
        "counts": current["counts"],
        "stale": False,
        "incomplete": False,
        "items": [
            {
                "path": item["path"],
                "category": item["source_type"],
                "action": item["action"],
                "status": "copied",
                "size": item["size"],
                "sha256": item["sha256"],
            }
            for item in current["items"]
        ],
        "errors": [],
        "manifest": MANIFEST_NAME,
    }
    (destination / MANIFEST_NAME).write_text(json.dumps(legacy), encoding="utf-8")

    legacy_result = verify_replica_manifest(destination)

    assert legacy_result["status"] == "verified"
    assert legacy_result["schema_version"] == 1
    assert legacy_result["mismatches"] == []

    legacy_raw = json.dumps(legacy, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    legacy_digest = hashlib.sha256(legacy_raw).hexdigest()
    upgraded = execute_replica(p, plan_replica(p, destination))
    assert upgraded.status == "completed"

    pointer = json.loads((destination / MANIFEST_NAME).read_text(encoding="utf-8"))
    assert pointer["schema"] == 2
    assert pointer["previous_manifest_sha256"] == legacy_digest
    assert (destination / ".localvault_manifests" / f"{legacy_digest}.json").read_bytes() == legacy_raw
    assert verify_replica_manifest(destination)["status"] == "verified"


def test_invalid_utf8_replica_manifest_pointer_returns_incomplete(tmp_path: Path):
    (tmp_path / MANIFEST_NAME).write_bytes(b"\xff")

    result = verify_replica_manifest(tmp_path)

    assert result["status"] == "incomplete"
    assert result["mismatches"] == [{"code": "operation_incomplete", "path": MANIFEST_NAME}]


def test_replica_manifest_chain_detects_removed_prior_version(tmp_path: Path):
    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    first = execute_replica(p, plan_replica(p, destination))
    second = execute_replica(p, plan_replica(p, destination))

    assert json.loads((destination / MANIFEST_NAME).read_text(encoding="utf-8"))["previous_manifest_sha256"] == first.manifest_sha256
    assert verify_replica_manifest(destination)["status"] == "verified"

    first.manifest_path.unlink()
    result = verify_replica_manifest(destination)

    assert result["status"] == "mismatch"
    assert result["mismatches"] == [{
        "code": "manifest_chain_missing",
        "path": first.manifest_path.relative_to(destination).as_posix(),
    }]


def test_replica_manifest_chain_detects_tampered_prior_version(tmp_path: Path):
    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    first = execute_replica(p, plan_replica(p, destination))
    execute_replica(p, plan_replica(p, destination))

    original = first.manifest_path.read_bytes()
    tampered = original.replace(b'"status":"completed"', b'"status":"tampered "')
    assert tampered != original
    first.manifest_path.write_bytes(tampered)

    result = verify_replica_manifest(destination)

    assert result["status"] == "mismatch"
    assert result["mismatches"] == [{
        "code": "manifest_chain_digest_mismatch",
        "path": first.manifest_path.relative_to(destination).as_posix(),
        "expected": first.manifest_sha256,
        "actual": hashlib.sha256(tampered).hexdigest(),
    }]


def test_replica_manifest_chain_detects_substituted_prior_version(tmp_path: Path):
    p, _ = _fixture(tmp_path / "source")
    other, _ = _fixture(tmp_path / "other_source")
    destination = tmp_path / "replica"
    other_destination = tmp_path / "other_replica"
    first = execute_replica(p, plan_replica(p, destination))
    execute_replica(p, plan_replica(p, destination))
    alternate = execute_replica(other, plan_replica(other, other_destination))
    alternate_raw = alternate.manifest_path.read_bytes()
    assert hashlib.sha256(alternate_raw).hexdigest() == alternate.manifest_sha256
    assert alternate.manifest_sha256 != first.manifest_sha256

    first.manifest_path.write_bytes(alternate_raw)

    result = verify_replica_manifest(destination)

    assert result["status"] == "mismatch"
    assert result["mismatches"] == [{
        "code": "manifest_chain_digest_mismatch",
        "path": first.manifest_path.relative_to(destination).as_posix(),
        "expected": first.manifest_sha256,
        "actual": alternate.manifest_sha256,
    }]


def test_replica_preserves_target_when_source_disappears_and_marks_stale(tmp_path: Path):
    p, source = _fixture(tmp_path)
    destination = tmp_path / "replica"
    execute_replica(p, plan_replica(p, destination))
    original_pointer = json.loads((destination / MANIFEST_NAME).read_text(encoding="utf-8"))
    source.unlink()

    plan = plan_replica(p, destination)
    assert plan.stale is True
    assert any(item.status == "source_missing_preserved" for item in plan.items)
    result = execute_replica(p, plan)

    assert result.status == "stale"
    assert result.manifest_path is None
    assert json.loads((destination / MANIFEST_NAME).read_text(encoding="utf-8"))["manifest_sha256"] == original_pointer["manifest_sha256"]
    assert verify_replica_manifest(destination)["status"] == "verified"
    assert (destination / "vault" / "photos" / "one.bin").read_bytes() == b"one"


def test_replica_interruption_leaves_no_final_partial_and_rerun_succeeds(monkeypatch, tmp_path: Path):
    p, source = _fixture(tmp_path)
    destination = tmp_path / "replica"

    monkeypatch.setattr("localvault.replica.copy_preserve", lambda *args, **kwargs: (_ for _ in ()).throw(OSError("interrupted")))
    result = execute_replica(p, plan_replica(p, destination))
    assert result.status == "incomplete"
    assert result.manifest_path is None
    assert not (destination / MANIFEST_NAME).exists()
    assert not (destination / ".localvault_manifests").exists()
    assert not (destination / "vault" / "photos" / "one.bin").exists()
    assert list(destination.parent.glob(".localvault_replica_staging_*"))

    monkeypatch.undo()
    retry_plan = plan_replica(p, destination)
    assert retry_plan.incomplete is True
    result = execute_replica(p, retry_plan)
    assert result.status == "completed"
    assert (destination / "vault" / "photos" / "one.bin").read_bytes() == b"one"


def test_replica_hash_mismatch_is_reported_without_promoting_item(monkeypatch, tmp_path: Path):
    p, source = _fixture(tmp_path)
    destination = tmp_path / "replica"

    def corrupt_copy(source_path, target_path, **kwargs):
        from localvault.utils import copy_preserve
        size = copy_preserve(source_path, target_path, **kwargs)
        target_path.write_bytes(b"tampered")
        return size

    monkeypatch.setattr("localvault.replica.copy_preserve", corrupt_copy)

    result = execute_replica(p, plan_replica(p, destination))

    assert result.status == "incomplete"
    assert not (destination / "vault" / "photos" / "one.bin").exists()


def test_replica_low_space_and_recursive_targets_are_rejected(monkeypatch, tmp_path: Path):
    p, _ = _fixture(tmp_path)
    monkeypatch.setattr("localvault.replica.shutil.disk_usage", lambda _: type("Usage", (), {"free": 0, "total": 1, "used": 1})())
    result = execute_replica(p, plan_replica(p, tmp_path / "replica"))
    assert result.status == "low_space"

    with pytest.raises(ReplicaValidationError):
        plan_replica(p, p.root / "vault" / "nested")
    with pytest.raises(ReplicaValidationError):
        plan_replica(p, p.root)


def test_replica_excludes_secret_config_and_logs(tmp_path: Path):
    p, _ = _fixture(tmp_path)
    (p.config / "auth.json").write_text("synthetic-secret", encoding="utf-8")
    (p.config / "gmail_token.json").write_text("synthetic-token", encoding="utf-8")
    (p.config / "google_oauth_client_secret.json").write_text("synthetic-client-secret", encoding="utf-8")
    (p.logs / "private.log").write_text("synthetic-log", encoding="utf-8")

    plan = plan_replica(p, tmp_path / "replica")
    paths_in_plan = {item.relative for item in plan.items}

    assert "config/config.yaml" in paths_in_plan
    assert not any(name in "/".join(paths_in_plan) for name in ("auth.json", "gmail_token.json", "google_oauth_client_secret.json", "private.log"))


def test_replica_versioned_manifest_and_restore_fixture(tmp_path: Path):
    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    first = execute_replica(p, plan_replica(p, destination))
    assert first.manifest_path.is_file()
    assert replica_status(p)["status"] == "not_configured"

    restore_destination = tmp_path / "restored"
    result = execute_restore(paths(destination), plan_restore(paths(destination), restore_destination))
    assert result.status == "completed"
    assert (restore_destination / "photos" / "one.bin").read_bytes() == b"one"
    restore_manifest = json.loads(result.manifest_path.read_text(encoding="utf-8"))
    assert restore_manifest["source_manifest"]["manifest_sha256"] == json.loads((destination / MANIFEST_NAME).read_text(encoding="utf-8"))["manifest_sha256"]


def test_restore_rejects_source_manifest_changed_after_planning(tmp_path: Path):
    from localvault.restore import RestoreValidationError

    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    execute_replica(p, plan_replica(p, destination))
    restore_plan = plan_restore(paths(destination), tmp_path / "restored")
    pointer = json.loads((destination / MANIFEST_NAME).read_text(encoding="utf-8"))
    (destination / pointer["manifest_file"]).write_bytes(b"changed")

    with pytest.raises(RestoreValidationError, match="manifest"):
        execute_restore(paths(destination), restore_plan)


def test_health_reports_configured_replica_only_after_manifest(tmp_path: Path):
    from localvault.health import health_snapshot

    p, _ = _fixture(tmp_path)
    destination = tmp_path / "replica"
    p.config.joinpath("config.yaml").write_text(yaml.safe_dump({"safety": {"minimum_free_gb": 0}, "replica": {"destination": str(destination)}}), encoding="utf-8")
    assert health_snapshot(p)["metrics"]["replica"]["status"] == "unavailable"
    execute_replica(p, plan_replica(p, destination))
    assert health_snapshot(p)["metrics"]["replica"]["status"] == "completed"


def test_replica_cli_requires_explicit_destination_and_honors_lock(tmp_path: Path):
    p, _ = _fixture(tmp_path)
    missing = runner.invoke(app, ["replica-plan", "--root", str(p.root)])
    assert missing.exit_code == 2
    assert json.loads(missing.output)["status"] == "rejected"

    lock = BackupLock(p.logs / "localvault_backup.lock")
    lock.acquire()
    try:
        conflict = runner.invoke(app, ["replica", "--root", str(p.root), "--destination", str(tmp_path / "replica")])
    finally:
        lock.release()
    assert conflict.exit_code == 1
    assert json.loads(conflict.output)["status"] == "lock_conflict"


def _fixture(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    (p.config / "config.yaml").write_text(yaml.safe_dump({"safety": {"minimum_free_gb": 0}}), encoding="utf-8")
    source = p.root / "vault" / "photos" / "one.bin"
    source.parent.mkdir(parents=True, exist_ok=True)
    source.write_bytes(b"one")
    with db.connect(p.db) as conn:
        db.upsert_file(conn, sha256=hashlib.sha256(b"one").hexdigest(), path=source, media_type="photo", size=3, source="synthetic")
    return p, source
