import hashlib
import json
import os
import subprocess
from datetime import datetime, timedelta, timezone
from pathlib import Path
from zipfile import ZipFile, ZipInfo

import pytest
import yaml
from typer.testing import CliRunner

from localvault import db, recovery
from localvault.cli import app
from localvault.config import ensure_directories
from localvault.auto_takeout import auto_takeout
from localvault.extract import safe_extract_zip
from localvault.gmail_takeout import ingest_gmail_takeout
from localvault.locks import BackupLock
from localvault.photos import ingest_photos_takeout
from localvault.recovery import _restore_matches_index, _write_fixture_zip, run_recovery_test
from localvault.reports import RunReport, mark_stale_running_runs, start_run
from localvault.restore import execute_restore, plan_restore
from localvault.utils import atomic_copy, sha256_file, temp_path_for
from localvault.verify import verify_vault


runner = CliRunner()


def _public_recovery_json(report: dict[str, object]) -> str:
    normalized = dict(report)
    normalized.pop("started_at_utc", None)
    normalized.pop("finished_at_utc", None)
    evidence = dict(normalized.get("evidence", {}))
    evidence.pop("run_id", None)
    normalized["evidence"] = evidence
    return json.dumps(normalized, ensure_ascii=False, separators=(",", ":"))


@pytest.fixture(autouse=True)
def isolate_recovery_json(tmp_path: Path, monkeypatch):
    monkeypatch.setattr(recovery, "RECOVERY_EVIDENCE_DIR", tmp_path / "recovery-evidence", raising=False)


def test_recovery_test_persists_each_result_as_atomic_synthetic_json(monkeypatch):
    evidence_dir = recovery.RECOVERY_EVIDENCE_DIR
    replaced = []
    original_replace = os.replace

    def record_replace(source, destination):
        if Path(destination).parent == evidence_dir:
            replaced.append(Path(destination))
        return original_replace(source, destination)

    monkeypatch.setattr(os, "replace", record_replace)

    first = run_recovery_test(sample_size=1)
    second = run_recovery_test(sample_size=1)

    assert first.get("synthetic_status") == second.get("synthetic_status") == "synthetic_passed"
    first_id = first["evidence"]["run_id"]
    second_id = second["evidence"]["run_id"]
    assert first_id != second_id
    first_path = evidence_dir / f"recovery-{first_id}.json"
    second_path = evidence_dir / f"recovery-{second_id}.json"
    assert json.loads(first_path.read_text(encoding="utf-8")) == first
    assert json.loads(second_path.read_text(encoding="utf-8")) == second
    assert first["evidence"] == {
        "format": "json",
        "synthetic": True,
        "persisted": True,
        "run_id": first_id,
    }
    assert replaced == [first_path, second_path]


def test_recovery_command_distinguishes_integrity_and_restore_status():
    result = runner.invoke(app, ["recovery-test"])

    assert result.exit_code == 0
    payload = json.loads(result.output)
    assert payload["integrity"]["status"] == "integrity_verified"
    assert payload["restore"]["status"] == "restore_drill_passed"
    assert payload["fixture"] == {"synthetic": True, "temporary": True, "bounded": True, "real_backup": False}


def test_recovery_drill_is_repeatable_and_sources_are_synthetic():
    first = run_recovery_test()
    second = run_recovery_test()

    assert first["status"] == second["status"] == "passed"
    assert first["restore"]["copied"] == second["restore"]["copied"]
    assert first["selected_sample"] == second["selected_sample"]
    assert first["selected_sample"]["count"] == first["restore"]["selected"]
    assert first["selected_sample"]["items"]
    assert all(not Path(item["path"]).is_absolute() for item in first["selected_sample"]["items"])
    assert set(first["stages"]) == {"ingestion", "integrity", "restore", "verification"}
    assert all(stage["status"] == "passed" for stage in first["stages"].values())
    assert first["started_at_utc"].endswith("+00:00")
    assert first["finished_at_utc"].endswith("+00:00")


def test_recovery_sample_policy_is_reproducible_and_verifies_only_requested_size():
    first = run_recovery_test(sample_size=2)
    second = run_recovery_test(sample_size=2)

    assert first["status"] == second["status"] == "passed"
    assert first["selected_sample"]["limit"] == 2
    assert first["selected_sample"]["order"] == "vault index id ascending"
    assert first["selected_sample"]["count"] == 2
    assert first["selected_sample"]["items"] == second["selected_sample"]["items"]
    assert first["stages"]["restore"]["selected"] == 2
    assert first["stages"]["verification"]["checked"] == 2
    assert first["synthetic_status"] == "synthetic_passed"
    assert first["evidence"]["format"] == "json"
    assert first["evidence"]["synthetic"] is True
    assert first["evidence"]["persisted"] is True


@pytest.mark.parametrize("sample_size", [0, -1, 1001, True, 1.5, "2"])
def test_recovery_sample_size_rejects_invalid_values_before_fixture_work(monkeypatch, sample_size):
    def reject_fixture_setup(*_args, **_kwargs):
        pytest.fail("invalid sample size started fixture setup")

    monkeypatch.setattr(recovery, "ensure_directories", reject_fixture_setup)

    with pytest.raises(ValueError, match="sample_size"):
        run_recovery_test(sample_size)


def test_recovery_test_cli_exposes_sample_size():
    result = runner.invoke(app, ["recovery-test", "--sample-size", "1"])

    assert result.exit_code == 0
    payload = json.loads(result.output)
    assert payload["selected_sample"]["limit"] == 1
    assert payload["stages"]["verification"]["checked"] == 1


def test_recovery_frequency_policy_skips_a_recent_run_before_fixture_work(monkeypatch):
    evidence_dir = recovery.RECOVERY_EVIDENCE_DIR
    evidence_dir.mkdir(parents=True)
    (evidence_dir / "recovery-prior.json").write_text(
        json.dumps({
            "status": "passed",
            "synthetic_status": "synthetic_passed",
            "started_at_utc": datetime.now(timezone.utc).isoformat(),
            "fixture": {"synthetic": True},
        }),
        encoding="utf-8",
    )

    def reject_fixture_setup(*_args, **_kwargs):
        pytest.fail("frequency gate started fixture setup")

    monkeypatch.setattr(recovery.tempfile, "TemporaryDirectory", reject_fixture_setup)

    result = recovery.run_recovery_test(sample_size=1, frequency="daily")

    assert result["status"] == "not_due"
    assert result["frequency_policy"]["frequency"] == "daily"
    assert result["frequency_policy"]["enforced"] is True


def test_recovery_frequency_cli_returns_not_due_without_running_a_second_drill(monkeypatch):
    evidence_dir = recovery.RECOVERY_EVIDENCE_DIR
    evidence_dir.mkdir(parents=True)
    (evidence_dir / "recovery-prior.json").write_text(
        json.dumps({
            "status": "passed",
            "synthetic_status": "synthetic_passed",
            "started_at_utc": datetime.now(timezone.utc).isoformat(),
            "fixture": {"synthetic": True},
        }),
        encoding="utf-8",
    )
    monkeypatch.setattr(
        recovery,
        "ensure_directories",
        lambda *_args, **_kwargs: pytest.fail("frequency CLI started fixture setup"),
    )

    result = runner.invoke(app, ["recovery-test", "--sample-size", "1", "--frequency", "daily"])

    assert result.exit_code == 0
    payload = json.loads(result.output)
    assert payload["status"] == "not_due"
    assert payload["frequency_policy"]["frequency"] == "daily"


def test_recovery_frequency_rejects_unbounded_value_before_fixture_work(monkeypatch):
    monkeypatch.setattr(
        recovery,
        "ensure_directories",
        lambda *_args, **_kwargs: pytest.fail("invalid frequency started fixture setup"),
    )

    with pytest.raises(ValueError, match="frequency"):
        recovery.run_recovery_test(frequency="hourly")


def test_recovery_frequency_allows_the_first_opted_in_drill():
    result = recovery.run_recovery_test(sample_size=1, frequency="daily")

    assert result["status"] == "passed"
    assert result["frequency_policy"] == {
        "frequency": "daily",
        "interval_seconds": 86400,
        "enforced": True,
        "next_eligible_at_utc": None,
        "not_due": False,
    }


def test_recovery_frequency_ignores_absent_or_malformed_prior_evidence():
    evidence_dir = recovery.RECOVERY_EVIDENCE_DIR

    assert recovery._latest_synthetic_recovery_time() is None

    evidence_dir.mkdir(parents=True)
    (evidence_dir / "recovery-malformed.json").write_text("{", encoding="utf-8")

    assert recovery._latest_synthetic_recovery_time() is None


def test_recovery_frequency_does_not_gate_on_failed_synthetic_evidence():
    evidence_dir = recovery.RECOVERY_EVIDENCE_DIR
    evidence_dir.mkdir(parents=True)
    (evidence_dir / "recovery-failed.json").write_text(
        json.dumps({
            "status": "failed",
            "synthetic_status": "synthetic_failed",
            "started_at_utc": datetime.now(timezone.utc).isoformat(),
            "fixture": {"synthetic": True},
        }),
        encoding="utf-8",
    )

    result = recovery.run_recovery_test(sample_size=1, frequency="daily")

    assert result["status"] == "passed"
    assert result["frequency_policy"]["not_due"] is False


@pytest.mark.parametrize(
    ("checked_at", "not_due"),
    [
        (datetime(2026, 12, 4, 11, 59, 59, tzinfo=timezone.utc), True),
        (datetime(2026, 12, 4, 12, 0, 0, tzinfo=timezone.utc), False),
    ],
)
def test_recovery_frequency_boundary_is_deterministic(monkeypatch, checked_at, not_due):
    previous = datetime(2026, 12, 3, 12, 0, 0, tzinfo=timezone.utc)
    monkeypatch.setattr(recovery, "_latest_synthetic_recovery_time", lambda: previous)

    policy = recovery._recovery_frequency_policy("daily", checked_at)

    assert policy["next_eligible_at_utc"] == "2026-12-04T12:00:00+00:00"
    assert policy["not_due"] is not_due


def test_recovery_test_cleans_up_temporary_restored_destination(monkeypatch):
    destinations = []
    original_plan_restore = recovery.plan_restore

    def record_destination(p, destination, **options):
        destinations.append(destination)
        return original_plan_restore(p, destination, **options)

    monkeypatch.setattr(recovery, "plan_restore", record_destination)

    result = run_recovery_test(sample_size=1)

    assert result["status"] == "passed"
    assert len(destinations) == 1
    assert not destinations[0].exists()


def test_recovery_evidence_is_persisted_before_temporary_fixture_cleanup(monkeypatch):
    evidence_dir = recovery.RECOVERY_EVIDENCE_DIR
    original_temporary_directory = recovery.tempfile.TemporaryDirectory
    cleanup_observations = []

    class ObserveTemporaryDirectory:
        def __init__(self, *args, **kwargs):
            self.directory = original_temporary_directory(*args, **kwargs)
            self.path = None

        def __enter__(self):
            self.path = self.directory.__enter__()
            return self.path

        def __exit__(self, *args):
            reports = list(evidence_dir.glob("recovery-*.json"))
            cleanup_observations.append((Path(self.path).exists(), bool(reports)))
            return self.directory.__exit__(*args)

    monkeypatch.setattr(recovery.tempfile, "TemporaryDirectory", ObserveTemporaryDirectory)

    result = run_recovery_test(sample_size=1)

    assert result["status"] == "passed"
    assert cleanup_observations == [(True, True)]


def test_recovery_report_keeps_injected_ingestion_failure_actionable(monkeypatch):
    def fail_ingestion(*_args, **_kwargs):
        raise OSError("synthetic ingestion interruption")

    monkeypatch.setattr("localvault.recovery.ingest_photos_takeout", fail_ingestion)

    result = run_recovery_test()

    assert result["status"] == "failed"
    assert result["stages"]["ingestion"]["status"] == "failed"
    assert any(
        failure["stage"] == "ingestion"
        and failure["file_class"] == "photo-ingestion"
        and "synthetic ingestion interruption" in failure["error"]
        for failure in result["failures"]
    )


def test_recovery_report_keeps_injected_restore_item_failure_actionable(monkeypatch):
    from localvault import recovery

    original_execute_restore = recovery.execute_restore

    def fail_item(p, plan):
        result = original_execute_restore(p, plan)
        result.plan.items[0].status = "error"
        result.plan.items[0].error = "synthetic restore item interruption"
        result.status = "partial"
        return result

    monkeypatch.setattr(recovery, "execute_restore", fail_item)

    result = run_recovery_test()

    assert result["status"] == "failed"
    assert result["stages"]["restore"]["status"] == "failed"
    assert any(
        failure["stage"] == "restore"
        and failure["file_class"]
        and "synthetic restore item interruption" in failure["error"]
        for failure in result["failures"]
    )


def test_recovery_report_fails_overall_when_verification_fails_after_restore(monkeypatch):
    def fail_verification(_p, destination, **_kwargs):
        assert destination.is_dir()
        assert any(path.is_file() for path in destination.rglob("*"))
        return [{
            "file_class": "photo",
            "item_path": "synthetic-photo.jpg",
            "error": "synthetic post-restore verification mismatch",
        }]

    monkeypatch.setattr("localvault.recovery._restore_match_failures", fail_verification)

    result = run_recovery_test()

    assert result["fixture"] == {"synthetic": True, "temporary": True, "bounded": True, "real_backup": False}
    assert result["stages"]["restore"]["status"] == "passed"
    assert result["stages"]["restore"]["copied"] == result["stages"]["restore"]["selected"] > 0
    assert result["stages"]["restore"]["errors"] == 0
    assert result["stages"]["verification"]["status"] == "failed"
    assert result["stages"]["verification"]["errors"] == 1
    assert result["failures"] == [{
        "stage": "verification",
        "file_class": "photo",
        "item_path": "synthetic-photo.jpg",
        "error": "synthetic post-restore verification mismatch",
    }]
    assert result["status"] == "failed"
    assert result["restore_drill_passed"] is False
    assert result["restore"]["status"] == "restore_drill_failed"


def test_recovery_drill_matches_public_report_with_injected_hasher():
    hashed_paths: list[Path] = []

    def injected_hash(path: Path) -> str:
        hashed_paths.append(path)
        return sha256_file(path)

    default_report = run_recovery_test()
    injected_report = run_recovery_test(hash_file=injected_hash)

    assert _public_recovery_json(injected_report) == _public_recovery_json(default_report)
    assert any("fixture" in path.parts for path in hashed_paths)
    assert any("restore" in path.parts for path in hashed_paths)


def test_recovery_drill_propagates_injected_copy_hash_failure():
    def fail_on_restored_copy(path: Path) -> str:
        if "restore" in path.parts:
            raise RuntimeError("synthetic copied-fixture hash failure")
        return sha256_file(path)

    with pytest.raises(RuntimeError, match="synthetic copied-fixture hash failure"):
        run_recovery_test(hash_file=fail_on_restored_copy)


def test_recovery_drill_matches_explicit_hash_v1_binary_when_pinned():
    binary_value = os.environ.get("LVAULT_HASH_V1_BINARY")
    expected_hash = os.environ.get("LVAULT_HASH_V1_SHA256")
    if binary_value is None and expected_hash is None:
        pytest.skip("optional hash-v1 parity skipped: set LVAULT_HASH_V1_BINARY and LVAULT_HASH_V1_SHA256")
    if not binary_value or not expected_hash or not Path(binary_value).is_absolute():
        pytest.fail("hash-v1 parity requires an absolute binary path and exact SHA-256")
    if len(expected_hash) != 64 or any(c not in "0123456789abcdefABCDEF" for c in expected_hash):
        pytest.fail("LVAULT_HASH_V1_SHA256 must be exactly 64 hexadecimal characters")

    binary = Path(binary_value)
    if binary.is_symlink() or not binary.is_file():
        pytest.fail("LVAULT_HASH_V1_BINARY must name an existing regular, non-symlink file")
    if hashlib.sha256(binary.read_bytes()).hexdigest().casefold() != expected_hash.casefold():
        pytest.fail("LVAULT_HASH_V1_BINARY SHA-256 does not match LVAULT_HASH_V1_SHA256")

    def hash_with_binary(path: Path) -> str:
        try:
            result = subprocess.run(
                [str(binary), "hash-v1", str(path)],
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=15,
                check=False,
            )
        except (OSError, subprocess.TimeoutExpired):
            raise RuntimeError("synthetic hash-v1 invocation failed") from None
        fields = result.stdout.rstrip("\r\n").split("\t")
        if result.returncode != 0 or len(fields) != 4 or fields[:3] != ["v1", "0", "ok"]:
            raise RuntimeError("synthetic hash-v1 returned an invalid result")
        digest = fields[3]
        if len(digest) != 64 or any(character not in "0123456789abcdef" for character in digest):
            raise RuntimeError("synthetic hash-v1 returned an invalid digest")
        return digest

    default_report = run_recovery_test()
    binary_report = run_recovery_test(hash_file=hash_with_binary)

    assert _public_recovery_json(binary_report) == _public_recovery_json(default_report)


@pytest.mark.skipif(os.name != "nt", reason="Windows short-name alias behavior only applies on Windows")
def test_recovery_index_containment_accepts_short_names_without_widening_root(tmp_path: Path):
    import ctypes

    p, source = _indexed_fixture(tmp_path)
    get_short_path_name = ctypes.WinDLL("kernel32", use_last_error=True).GetShortPathNameW
    get_short_path_name.argtypes = [ctypes.c_wchar_p, ctypes.POINTER(ctypes.c_wchar), ctypes.c_uint32]
    get_short_path_name.restype = ctypes.c_uint32
    buffer = ctypes.create_unicode_buffer(32768)
    copied = get_short_path_name(str(source), buffer, len(buffer))
    assert copied > 0
    short_source = Path(buffer.value)
    if str(short_source).casefold() == str(source.resolve()).casefold():
        pytest.skip("This Windows volume does not provide a distinct 8.3 alias")

    destination = tmp_path / "restore"
    restored = destination / source.relative_to((p.root / "vault").resolve())
    restored.parent.mkdir(parents=True)
    restored.write_bytes(source.read_bytes())
    with db.connect(p.db) as conn:
        conn.execute("UPDATE files SET path = ?", (str(short_source),))

    assert _restore_matches_index(p, destination) is True


@pytest.mark.skipif(os.name != "nt", reason="Windows path alias behavior only applies on Windows")
def test_recovery_index_rejects_file_outside_vault_even_when_resolved(tmp_path: Path):
    p, source = _indexed_fixture(tmp_path)
    outside = tmp_path / "outside.bin"
    outside.write_bytes(source.read_bytes())
    with db.connect(p.db) as conn:
        conn.execute("UPDATE files SET path = ?", (str(outside),))

    assert _restore_matches_index(p, tmp_path / "restore") is False


def test_duplicate_synthetic_source_is_skipped_without_new_index_rows(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    first = _write_fixture_zip(p.google_takeout_inbox / "first.zip", marker="duplicate")
    second = first
    first_report = RunReport(source="synthetic", mode="ingest")
    ingest_photos_takeout(p, first_report, zip_paths=[first])
    ingest_gmail_takeout(p, first_report, zip_paths=[first])
    with db.connect(p.db) as conn:
        before = conn.execute("SELECT COUNT(*) FROM files").fetchone()[0]

    second_report = RunReport(source="synthetic", mode="ingest")
    ingest_photos_takeout(p, second_report, zip_paths=[second])
    ingest_gmail_takeout(p, second_report, zip_paths=[second])
    with db.connect(p.db) as conn:
        after = conn.execute("SELECT COUNT(*) FROM files").fetchone()[0]

    assert second_report.skipped_duplicates >= 2
    assert after == before


def test_multi_zip_failure_gates_ingest_and_retry_processes_remaining_zip(monkeypatch, tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    downloads = tmp_path / "Downloads"
    downloads.mkdir()
    (p.config / "config.yaml").write_text(yaml.safe_dump({"source_sync": {"google_takeout_sources": [str(downloads)]}}), encoding="utf-8")
    first = _write_fixture_zip(downloads / "first.zip", marker="first")
    second = _write_fixture_zip(downloads / "second.zip", marker="second")
    original_copy = __import__("localvault.auto_takeout", fromlist=["atomic_copy"]).atomic_copy

    def fail_second(source, destination, **kwargs):
        if source == second:
            raise OSError("synthetic copy interruption")
        return original_copy(source, destination, **kwargs)

    monkeypatch.setattr("localvault.auto_takeout.atomic_copy", fail_second)
    first_report = auto_takeout(p, RunReport(source="synthetic", mode="auto"))
    assert first_report.failed_count == 1
    assert not list(p.root.glob("vault/gmail/messages/*.eml"))

    monkeypatch.undo()
    retry_report = auto_takeout(p, RunReport(source="synthetic", mode="auto"))
    assert retry_report.failed_count == 0
    assert retry_report.imported_count >= 1
    assert (p.google_takeout_inbox / first.name).exists()
    assert (p.google_takeout_inbox / second.name).exists()


def test_corrupted_indexed_file_verify_and_restore_report_failure(tmp_path: Path):
    p, source = _indexed_fixture(tmp_path)
    source.write_bytes(b"corrupt")
    verify_report = RunReport(source="vault", mode="verify_full")
    verify_vault(p, verify_report)
    assert verify_report.failed_count == 1

    result = execute_restore(p, plan_restore(p, tmp_path / "restore"))
    assert result.status == "partial"
    assert result.public()["counts"]["errors"] == 1


def test_missing_indexed_file_has_clean_error_and_orphan_is_not_restored(tmp_path: Path):
    p, source = _indexed_fixture(tmp_path)
    source.unlink()
    orphan = p.root / "vault" / "orphan.bin"
    orphan.write_bytes(b"orphan")
    result = execute_restore(p, plan_restore(p, tmp_path / "restore"))

    assert result.status == "partial"
    assert result.public()["counts"]["errors"] == 1
    assert not (tmp_path / "restore" / "orphan.bin").exists()


def test_low_space_is_checked_before_restore(monkeypatch, tmp_path: Path):
    from localvault import health

    monkeypatch.setattr(health, "disk_usage", lambda _: os.statvfs(tmp_path) if False else type("Usage", (), {"total": 100, "used": 90, "free": 10})())
    p, _ = _indexed_fixture(tmp_path)
    snapshot = health.health_snapshot(p)

    assert snapshot["metrics"]["filesystem"]["low_space"] is True
    assert not (tmp_path / "restore").exists()


def test_stale_run_and_lock_are_recoverable(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    report = RunReport(source="synthetic", mode="recovery", started_at=(datetime.now(timezone.utc) - timedelta(hours=13)).isoformat())
    start_run(p.db, report)
    assert mark_stale_running_runs(p.db) == 1

    lock_path = p.logs / "localvault_backup.lock"
    lock_path.write_text('{"started_at":"2020-01-01T00:00:00+00:00"}', encoding="utf-8")
    lock = BackupLock(lock_path)
    lock.acquire()
    lock.release()
    assert not lock_path.exists()


def test_zip_traversal_and_symlink_hazards_are_rejected(tmp_path: Path):
    traversal = tmp_path / "traversal.zip"
    with ZipFile(traversal, "w") as archive:
        archive.writestr("../escape.txt", b"escape")
    with pytest.raises(ValueError):
        safe_extract_zip(traversal, tmp_path / "out")

    symlink = tmp_path / "symlink.zip"
    info = ZipInfo("link")
    info.create_system = 3
    info.external_attr = (0o120777 << 16) | 0xA000
    with ZipFile(symlink, "w") as archive:
        archive.writestr(info, b"target")
    with pytest.raises(ValueError):
        safe_extract_zip(symlink, tmp_path / "out")


def test_atomic_copy_interruption_leaves_no_partial_and_retry_succeeds(monkeypatch, tmp_path: Path):
    source = tmp_path / "source.bin"
    destination = tmp_path / "destination.bin"
    source.write_bytes(b"synthetic-bytes")

    def interrupted(*args, **kwargs):
        raise OSError("synthetic interruption")

    monkeypatch.setattr("localvault.utils.shutil.copyfileobj", interrupted)
    with pytest.raises(OSError):
        atomic_copy(source, destination)
    assert not destination.exists()
    assert not temp_path_for(destination).exists()

    monkeypatch.undo()
    atomic_copy(source, destination)
    assert sha256_file(source) == sha256_file(destination)


def test_restore_manifest_is_truthful_after_rerun(tmp_path: Path):
    p, _ = _indexed_fixture(tmp_path)
    destination = tmp_path / "restore"
    execute_restore(p, plan_restore(p, destination))
    second = execute_restore(p, plan_restore(p, destination))
    manifest = json.loads(second.manifest_path.read_text(encoding="utf-8"))

    assert manifest["counts"] == {"selected": 1, "copied": 0, "skipped": 1, "renamed": 0, "overwritten": 0, "errors": 0, "bytes": 0}


def _indexed_fixture(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    source = p.root / "vault" / "synthetic" / "item.bin"
    source.parent.mkdir(parents=True, exist_ok=True)
    data = b"indexed synthetic item"
    source.write_bytes(data)
    with db.connect(p.db) as conn:
        db.upsert_file(conn, sha256=hashlib.sha256(data).hexdigest(), path=source, media_type="photo", size=len(data), source="synthetic")
    return p, source


def _restore_drill_vault(tmp_path: Path):
    p = ensure_directories(tmp_path / "drill-vault")
    db.init_db(p.db)
    files = []
    with db.connect(p.db) as conn:
        for name, data in (("one.jpg", b"synthetic-photo-one"), ("two.jpg", b"synthetic-photo-two"), ("three.jpg", b"synthetic-photo-three")):
            path = p.photos / "2026" / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
            db.upsert_file(conn, sha256=hashlib.sha256(data).hexdigest(), path=path, media_type="photo", size=len(data), source="synthetic-test")
            files.append((path, data))
    return p, files


def _seal_restore_drill_manifest(p, *, object_limit=None):
    from localvault.backup_manifest import ManifestObject, seal_manifest

    with db.connect(p.db) as conn:
        cursor = conn.execute(
            "INSERT INTO backup_runs (source,mode,started_at,finished_at,status) VALUES (?,?,?,?,?)",
            ("vault", "daily_backup", "2026-12-05T12:00:00+00:00", "2026-12-05T12:01:00+00:00", "ok"),
        )
        run_id = int(cursor.lastrowid)
        rows = conn.execute("SELECT id,size,sha256 FROM files ORDER BY id").fetchall()
        if object_limit is not None:
            rows = rows[:object_limit]
        objects = [ManifestObject(int(row["id"]), int(row["size"]), str(row["sha256"])) for row in rows]
        seal_manifest(conn, run_id, "2026-12-05T12:00:00+00:00", "2026-12-05T12:01:00+00:00", objects)
        seal = conn.execute("SELECT sha256 FROM backup_manifests WHERE run_id=?", (run_id,)).fetchone()
    return run_id, str(seal["sha256"])


def test_restore_drill_fails_when_post_copy_verification_fails(tmp_path: Path, monkeypatch):
    p, _source_files = _restore_drill_vault(tmp_path)
    monkeypatch.setattr(recovery.tempfile, "tempdir", str(tmp_path))

    def fail_verification(_p, destination, **_kwargs):
        assert any(path.is_file() for path in destination.rglob("*"))
        return [{
            "file_class": "photo",
            "item_path": "synthetic-photo.jpg",
            "error": "synthetic post-copy verification mismatch",
        }]

    monkeypatch.setattr(recovery, "_restore_match_failures", fail_verification)

    result = recovery.run_restore_drill(p.root, sample_size=1, max_bytes=1024, synthetic=True)

    assert result["stages"]["restore"]["status"] == "passed"
    assert result["stages"]["restore"]["copied"] == result["stages"]["restore"]["selected"] > 0
    assert result["stages"]["verification"] == {"status": "failed", "checked": 1, "errors": 1}
    assert result["failures"] == [{
        "stage": "verification",
        "file_class": "photo",
        "item_path": "synthetic-photo.jpg",
        "error": "synthetic post-copy verification mismatch",
    }]
    assert result["status"] == "failed"
    assert result["stages"]["cleanup"] == {"status": "passed", "temporary_data_removed": True}
    assert result["evidence"]["persisted"] is True
    assert recovery.latest_restore_drill(p.root)["status"] == "failed"
    assert list(tmp_path.glob("localvault-restore-drill-*")) == []


def test_real_restore_drill_is_bounded_repeatable_and_cleans_up_synthetic_fixture(tmp_path: Path, monkeypatch):
    assert callable(getattr(recovery, "run_restore_drill", None)), "real restore drill API is missing"
    assert callable(getattr(recovery, "latest_restore_drill", None)), "real restore drill evidence loader is missing"
    p, source_files = _restore_drill_vault(tmp_path)
    monkeypatch.setattr(recovery.tempfile, "tempdir", str(tmp_path))
    source_before = {path: path.read_bytes() for path, _ in source_files}

    first = recovery.run_restore_drill(p.root, sample_size=2, max_bytes=1024, synthetic=True)
    second = recovery.run_restore_drill(p.root, sample_size=2, max_bytes=1024, synthetic=True)

    assert first["status"] == second["status"] == "passed"
    assert first["selected_sample"] == second["selected_sample"]
    assert first["selected_sample"]["order"] == "vault index id ascending"
    assert first["selected_sample"]["count"] == 2
    assert first["selected_sample"]["total_bytes"] <= 1024
    assert first["stages"]["restore"]["copied"] == 2
    assert first["stages"]["verification"]["checked"] == 2
    assert first["stages"]["cleanup"]["status"] == "passed"
    assert first["fixture"] == {"synthetic": True, "temporary": True, "bounded": True, "real_backup": False}
    assert {path: path.read_bytes() for path, _ in source_files} == source_before
    assert list(tmp_path.glob("localvault-restore-drill-*")) == []
    assert first["evidence"]["persisted"] is True
    assert first["evidence"]["backup_manifest"] == {"status": "unlinked"}
    assert recovery.latest_restore_drill(p.root)["evidence"]["run_id"] == second["evidence"]["run_id"]


def test_restore_drill_pins_and_records_exact_backup_manifest(tmp_path: Path):
    p, source_files = _restore_drill_vault(tmp_path)
    run_id, digest = _seal_restore_drill_manifest(p, object_limit=2)
    expected_hashes = {hashlib.sha256(data).hexdigest() for _path, data in source_files[:2]}

    result = recovery.run_restore_drill(p.root, sample_size=3, max_bytes=1024, synthetic=True, backup_run_id=run_id)

    assert result["status"] == "passed"
    assert result["selected_sample"]["count"] == 2
    assert {item["sha256"] for item in result["selected_sample"]["items"]} == expected_hashes
    assert result["evidence"]["backup_manifest"] == {
        "status": "verified", "run_id": run_id, "schema_version": 1, "sha256": digest,
    }
    persisted = recovery.latest_restore_drill(p.root)
    assert persisted["status"] == "passed"
    assert persisted["evidence"]["backup_manifest"] == result["evidence"]["backup_manifest"]


@pytest.mark.parametrize("failure", ["missing", "invalid", "mismatched"])
def test_restore_drill_rejects_unverifiable_backup_manifest(tmp_path: Path, failure: str):
    p, source_files = _restore_drill_vault(tmp_path)
    if failure == "missing":
        run_id = 999
    else:
        run_id, _digest = _seal_restore_drill_manifest(p)
        if failure == "invalid":
            payload = '{"schema_version":99}'
            digest = hashlib.sha256(payload.encode("utf-8")).hexdigest()
            with db.connect(p.db) as conn:
                conn.execute("UPDATE backup_manifests SET payload=?,sha256=? WHERE run_id=?", (payload, digest, run_id))
        else:
            source_files[0][0].write_bytes(b"changed after the manifest was sealed")

    result = recovery.run_restore_drill(p.root, sample_size=1, max_bytes=1024, synthetic=True, backup_run_id=run_id)

    assert result["status"] == "failed"
    assert result["stages"]["preflight"]["status"] == "failed"
    assert result["stages"]["restore"]["status"] == "not_run"
    assert result["evidence"]["backup_manifest"] == {"status": "failed", "run_id": run_id}
    persisted = recovery.latest_restore_drill(p.root)
    assert persisted["status"] == "failed"
    assert persisted["evidence"]["backup_manifest"] == result["evidence"]["backup_manifest"]


def test_restore_drill_rejects_a_sample_over_the_byte_budget_before_copying(tmp_path: Path):
    p, _source_files = _restore_drill_vault(tmp_path)

    result = recovery.run_restore_drill(p.root, sample_size=1, max_bytes=1, synthetic=True)

    assert result["status"] == "failed"
    assert result["stages"]["preflight"]["status"] == "failed"
    assert result["stages"]["restore"]["status"] == "not_run"
    assert result["failures"][0]["stage"] == "preflight"
    assert result["failures"][0]["file_class"] == "photo"
    assert result["stages"]["cleanup"]["status"] == "passed"


def test_latest_restore_drill_accepts_legacy_evidence_without_manifest_link(tmp_path: Path):
    p, _source_files = _restore_drill_vault(tmp_path)
    result = recovery.run_restore_drill(p.root, sample_size=1, max_bytes=1024, synthetic=True)
    report_path = p.reports / "restore-drills" / f"restore-drill-{result['evidence']['run_id']}.json"
    record = json.loads(report_path.read_text(encoding="utf-8"))
    del record["evidence"]["backup_manifest"]
    report_path.write_text(json.dumps(record), encoding="utf-8")

    latest = recovery.latest_restore_drill(p.root)

    assert latest["status"] == "passed"
    assert "backup_manifest" not in latest["evidence"]


def test_restore_drill_uses_actual_source_size_for_its_byte_budget(tmp_path: Path):
    p, source_files = _restore_drill_vault(tmp_path)
    source, _original_data = source_files[0]
    expanded_data = b"synthetic-expanded-file" * 100
    source.write_bytes(expanded_data)
    with db.connect(p.db) as conn:
        conn.execute(
            "UPDATE files SET sha256 = ?, size = 1 WHERE path = ?",
            (hashlib.sha256(expanded_data).hexdigest(), str(source)),
        )

    result = recovery.run_restore_drill(p.root, sample_size=1, max_bytes=1024, synthetic=True)

    assert result["status"] == "failed"
    assert result["stages"]["preflight"]["status"] == "failed"
    assert result["stages"]["restore"]["status"] == "not_run"
    assert result["selected_sample"]["total_bytes"] == len(expanded_data)


def test_restore_drill_records_temporary_destination_setup_failure(tmp_path: Path, monkeypatch):
    p, _source_files = _restore_drill_vault(tmp_path)

    def reject_temporary_destination(*_args, **_kwargs):
        raise OSError("synthetic temp setup failure")

    monkeypatch.setattr(recovery.tempfile, "TemporaryDirectory", reject_temporary_destination)

    result = recovery.run_restore_drill(p.root, sample_size=1, max_bytes=1024, synthetic=True)

    assert result["status"] == "failed"
    assert result["stages"]["preflight"]["status"] == "failed"
    assert result["stages"]["cleanup"]["status"] == "passed"
    assert result["failures"][0]["stage"] == "preflight"
    assert result["failures"][0]["file_class"] == "temporary-storage"
    assert result["evidence"]["persisted"] is True


def test_restore_drill_frequency_skips_after_a_recent_success(tmp_path: Path, monkeypatch):
    p, _source_files = _restore_drill_vault(tmp_path)
    monkeypatch.setattr(recovery.tempfile, "tempdir", str(tmp_path))
    recovery.run_restore_drill(p.root, sample_size=1, max_bytes=1024, synthetic=True)

    result = recovery.run_restore_drill(p.root, sample_size=1, frequency="weekly", max_bytes=1024, synthetic=True)

    assert result["status"] == "not_due"
    assert result["frequency_policy"]["frequency"] == "weekly"
    assert result["evidence"]["persisted"] is False


def test_restore_drill_weekly_schedule_is_due_seven_days_after_run_started(tmp_path: Path):
    p, _source_files = _restore_drill_vault(tmp_path)
    result = recovery.run_restore_drill(p.root, sample_size=1, max_bytes=1024, synthetic=True)
    started_at = datetime.fromisoformat(result["started_at_utc"])
    result["finished_at_utc"] = (started_at + timedelta(seconds=30)).isoformat()
    report_path = p.reports / "restore-drills" / f"restore-drill-{result['evidence']['run_id']}.json"
    report_path.write_text(json.dumps(result), encoding="utf-8")

    policy = recovery._restore_drill_frequency_policy(
        p.root,
        "weekly",
        started_at + timedelta(days=7),
        synthetic=True,
    )

    assert policy["not_due"] is False


def test_restore_drill_rejects_unbounded_options_before_reading_the_vault(tmp_path: Path, monkeypatch):
    p, _source_files = _restore_drill_vault(tmp_path)

    def fail_if_planning(*_args, **_kwargs):
        pytest.fail("invalid drill options reached restore planning")

    monkeypatch.setattr(recovery, "plan_restore", fail_if_planning)
    with pytest.raises(ValueError, match="sample_size"):
        recovery.run_restore_drill(p.root, sample_size=0, max_bytes=1024)
    with pytest.raises(ValueError, match="max_bytes"):
        recovery.run_restore_drill(p.root, sample_size=1, max_bytes=0)


def test_latest_restore_drill_fails_closed_on_newer_malformed_evidence(tmp_path: Path):
    p, _source_files = _restore_drill_vault(tmp_path)
    recovery.run_restore_drill(p.root, sample_size=1, max_bytes=1024, synthetic=True)
    malformed = p.reports / "restore-drills" / "restore-drill-newer.json"
    malformed.write_text("{", encoding="utf-8")
    info = malformed.stat()
    os.utime(malformed, ns=(info.st_atime_ns, info.st_mtime_ns + 10_000_000_000))

    result = recovery.latest_restore_drill(p.root)

    assert result["status"] == "unknown"
    assert result["evidence"]["persisted"] is True


def test_latest_restore_drill_fails_closed_when_evidence_directory_is_unsafe(tmp_path: Path, monkeypatch):
    p, _source_files = _restore_drill_vault(tmp_path)

    def reject_evidence_path(_root):
        raise recovery.RestoreValidationError("unsafe evidence directory")

    monkeypatch.setattr(recovery, "_restore_drill_evidence_dir", reject_evidence_path)

    result = recovery.latest_restore_drill(p.root)

    assert result["status"] == "unknown"
    assert result["evidence"]["persisted"] is True


def test_recovery_drill_cli_uses_a_synthetic_fixture_and_omits_sample_paths(tmp_path: Path):
    p, _source_files = _restore_drill_vault(tmp_path)

    result = runner.invoke(app, ["recovery-drill", "--root", str(p.root), "--sample-size", "1", "--max-bytes", "1024"])

    assert result.exit_code == 0
    payload = json.loads(result.output)
    assert payload["status"] == "passed"
    assert payload["selected_count"] == 1
    assert payload["backup_manifest"] == {"status": "unlinked"}
    assert "one.jpg" not in result.output


def test_recovery_drill_cli_can_pin_a_backup_manifest(tmp_path: Path):
    p, _source_files = _restore_drill_vault(tmp_path)
    run_id, digest = _seal_restore_drill_manifest(p)

    result = runner.invoke(app, ["recovery-drill", "--root", str(p.root), "--sample-size", "1", "--max-bytes", "1024", "--backup-run-id", str(run_id)])

    assert result.exit_code == 0
    payload = json.loads(result.output)
    assert payload["status"] == "passed"
    assert payload["backup_manifest"] == {"status": "verified", "run_id": run_id, "schema_version": 1, "sha256": digest}
