import hashlib
import json
import os
from pathlib import Path

from localvault import db
from localvault.cli import app
from localvault.config import ensure_directories
from localvault.photos import scan_existing_media
from localvault.reports import RunReport
from typer.testing import CliRunner


def test_scan_existing_media_dry_run_does_not_insert_files_row(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    media = p.photos / "photo.jpg"
    media.write_bytes(b"fixture photo")

    report = scan_existing_media(p, RunReport(source="test", mode="scan_media"), dry_run=True)

    assert report.imported_count == 1
    assert media.read_bytes() == b"fixture photo"
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT COUNT(*) FROM files").fetchone()[0] == 0


def test_scan_indexes_new_media_and_sidecar_without_mutating_source_files(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    media = p.photos / "photo.jpg"
    sidecar = media.with_name(media.name + ".json")
    media.write_bytes(b"not an image, but a stable fixture")
    sidecar.write_text(json.dumps({"photoTakenTime": {"timestamp": "1600000000"}}), encoding="utf-8")
    before = {path: (path.read_bytes(), path.stat().st_mtime_ns) for path in (media, sidecar)}

    report = scan_existing_media(p, RunReport(source="test", mode="scan_media"))

    assert report.failed_count == 0
    with db.connect(p.db) as conn:
        row = conn.execute("SELECT * FROM photo_items WHERE path=?", (str(media),)).fetchone()
        indexed_file = conn.execute("SELECT sha256,size FROM files WHERE path=?", (str(media),)).fetchone()
    assert row is not None
    assert row["sha256"] == hashlib.sha256(before[media][0]).hexdigest()
    assert row["sidecar_path"] == str(sidecar)
    assert row["sidecar_sha256"] == hashlib.sha256(before[sidecar][0]).hexdigest()
    assert row["google_metadata_date"] == "2020-09-13T12:26:40+00:00"
    assert row["is_available"] == 1
    assert indexed_file["sha256"] == row["sha256"]
    assert {path: (path.read_bytes(), path.stat().st_mtime_ns) for path in before} == before


def test_scan_preserves_legacy_creation_date_when_media_is_unchanged(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    media = p.photos / "legacy.jpg"
    media.write_bytes(b"legacy photo fixture")
    scan_existing_media(p, RunReport(source="test", mode="scan_media"))

    legacy_creation_date = "2005-01-02T03:04:05+00:00"
    with db.connect(p.db) as conn:
        conn.execute(
            """UPDATE photo_items
               SET creation_date=?, exif_date=?, capture_time=NULL, sidecar_sha256=NULL, mtime_ns=NULL
               WHERE path=?""",
            (legacy_creation_date, legacy_creation_date, str(media)),
        )

    scan_existing_media(p, RunReport(source="test", mode="scan_media"))

    with db.connect(p.db) as conn:
        row = conn.execute("SELECT creation_date,capture_time FROM photo_items WHERE path=?", (str(media),)).fetchone()
    assert row["creation_date"] == legacy_creation_date
    assert row["capture_time"] is None


def test_scan_hashes_a_sidecar_only_once_per_pass(tmp_path: Path, monkeypatch):
    from localvault import photos

    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    media = p.photos / "photo.jpg"
    sidecar = media.with_name(media.name + ".json")
    media.write_bytes(b"fixture media")
    sidecar.write_text("{}", encoding="utf-8")
    calls = {}
    real_hash = photos.sha256_file

    def counted_hash(path):
        calls[path] = calls.get(path, 0) + 1
        return real_hash(path)

    monkeypatch.setattr(photos, "sha256_file", counted_hash)
    scan_existing_media(p, RunReport(source="test", mode="scan_media"))

    assert calls[media] == 1
    assert calls[sidecar] == 1


def test_scan_detects_same_size_same_mtime_replacement_and_sidecar_metadata_change(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    media = p.photos / "photo.jpg"
    sidecar = media.with_name(media.name + ".json")
    media.write_bytes(b"first-media-bytes")
    sidecar.write_text(json.dumps({"photoTakenTime": {"timestamp": "1600000000"}}), encoding="utf-8")
    media_mtime = media.stat().st_mtime_ns
    sidecar_mtime = sidecar.stat().st_mtime_ns
    scan_existing_media(p, RunReport(source="test", mode="scan_media"))

    media.write_bytes(b"other-media-bytes")
    os.utime(media, ns=(media.stat().st_atime_ns, media_mtime))
    sidecar.write_text(json.dumps({"photoTakenTime": {"timestamp": "1600000001"}}), encoding="utf-8")
    os.utime(sidecar, ns=(sidecar.stat().st_atime_ns, sidecar_mtime))
    assert media.stat().st_size == len(b"first-media-bytes")
    assert media.stat().st_mtime_ns == media_mtime
    assert sidecar.stat().st_mtime_ns == sidecar_mtime

    scan_existing_media(p, RunReport(source="test", mode="scan_media"))

    expected_hash = hashlib.sha256(b"other-media-bytes").hexdigest()
    with db.connect(p.db) as conn:
        rows = conn.execute("SELECT sha256,google_metadata_date FROM photo_items WHERE path=?", (str(media),)).fetchall()
        file_row = conn.execute("SELECT sha256 FROM files WHERE path=?", (str(media),)).fetchone()
    assert len(rows) == 1
    assert rows[0]["sha256"] == expected_hash
    assert rows[0]["google_metadata_date"] == "2020-09-13T12:26:41+00:00"
    assert file_row["sha256"] == expected_hash


def test_scan_marks_missing_and_restored_media_and_skips_unchanged_extraction(tmp_path: Path, monkeypatch):
    from localvault import photos

    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    media = p.photos / "photo.jpg"
    media.write_bytes(b"stable fixture bytes")
    calls = 0
    real_extract = photos.extract_photo_metadata

    def counted_extract(media_path, sidecar_path):
        nonlocal calls
        calls += 1
        return real_extract(media_path, sidecar_path)

    monkeypatch.setattr(photos, "extract_photo_metadata", counted_extract)
    scan_existing_media(p, RunReport(source="test", mode="scan_media"))
    with db.connect(p.db) as conn:
        row = conn.execute("SELECT imported_at FROM photo_items WHERE path=?", (str(media),)).fetchone()
    assert row is not None
    original_imported_at = row["imported_at"]
    scan_existing_media(p, RunReport(source="test", mode="scan_media"))
    assert calls == 1
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT imported_at FROM photo_items WHERE path=?", (str(media),)).fetchone()[0] == original_imported_at

    media.unlink()
    scan_existing_media(p, RunReport(source="test", mode="scan_media"))
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT is_available FROM photo_items WHERE path=?", (str(media),)).fetchone()[0] == 0

    media.write_bytes(b"stable fixture bytes")
    scan_existing_media(p, RunReport(source="test", mode="scan_media"))
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT is_available FROM photo_items WHERE path=?", (str(media),)).fetchone()[0] == 1


def test_scan_media_command_updates_changed_missing_and_restored_media(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    media = p.photos / "photo.jpg"
    media.write_bytes(b"original fixture bytes")
    runner = CliRunner()

    def scan():
        result = runner.invoke(app, ["scan-media", "--root", str(p.root)])
        assert result.exit_code == 0, result.output

    scan()
    media.write_bytes(b"changed fixture bytes")
    scan()
    with db.connect(p.db) as conn:
        changed = conn.execute("SELECT sha256,is_available FROM photo_items WHERE path=?", (str(media),)).fetchone()
    assert changed["sha256"] == hashlib.sha256(b"changed fixture bytes").hexdigest()
    assert changed["is_available"] == 1

    media.unlink()
    scan()
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT is_available FROM photo_items WHERE path=?", (str(media),)).fetchone()[0] == 0

    media.write_bytes(b"changed fixture bytes")
    scan()
    with db.connect(p.db) as conn:
        restored = conn.execute("SELECT sha256,is_available FROM photo_items WHERE path=?", (str(media),)).fetchone()
    assert restored["sha256"] == hashlib.sha256(b"changed fixture bytes").hexdigest()
    assert restored["is_available"] == 1


def test_scan_media_command_preserves_rows_when_media_root_was_missing(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    media = p.photos / "photo.jpg"
    media.write_bytes(b"indexed before root loss")
    runner = CliRunner()

    def scan():
        result = runner.invoke(app, ["scan-media", "--root", str(p.root)])
        assert result.exit_code == 0, result.output

    scan()
    media.unlink()
    p.photos.rmdir()

    scan()

    with db.connect(p.db) as conn:
        row = conn.execute("SELECT is_available FROM photo_items WHERE path=?", (str(media),)).fetchone()
    assert row["is_available"] == 1


def test_scan_keeps_completed_file_work_when_another_file_fails_and_resumes(tmp_path: Path, monkeypatch):
    from localvault import photos

    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    first = p.photos / "a.jpg"
    second = p.photos / "b.jpg"
    missing = p.photos / "c.jpg"
    missing.write_bytes(b"indexed before interruption")
    scan_existing_media(p, RunReport(source="test", mode="scan_media"))
    missing.unlink()
    first.write_bytes(b"first fixture")
    second.write_bytes(b"second fixture")
    real_hash = photos.sha256_file

    def fail_second(path):
        if path == second:
            raise OSError("temporary fixture read failure")
        return real_hash(path)

    monkeypatch.setattr(photos, "sha256_file", fail_second)
    try:
        interrupted = scan_existing_media(p, RunReport(source="test", mode="scan_media"))
    except OSError:
        interrupted = None
    with db.connect(p.db) as conn:
        first_indexed = conn.execute("SELECT COUNT(*) FROM photo_items WHERE path=?", (str(first),)).fetchone()[0]
        second_indexed = conn.execute("SELECT COUNT(*) FROM photo_items WHERE path=?", (str(second),)).fetchone()[0]
        missing_status = conn.execute("SELECT is_available FROM photo_items WHERE path=?", (str(missing),)).fetchone()[0]
    assert interrupted is not None and interrupted.failed_count == 1
    assert first_indexed == 1
    assert second_indexed == 0
    assert missing_status == 1

    monkeypatch.setattr(photos, "sha256_file", real_hash)
    resumed = scan_existing_media(p, RunReport(source="test", mode="scan_media"))
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT COUNT(*) FROM photo_items WHERE path IN (?,?)", (str(first), str(second))).fetchone()[0] == 2
        assert conn.execute("SELECT is_available FROM photo_items WHERE path=?", (str(missing),)).fetchone()[0] == 0
    assert resumed.failed_count == 0


def test_scan_preserves_existing_file_provenance_when_content_changes(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    media = p.photos / "photo.jpg"
    original = p.google_takeout_inbox / "photo.jpg"
    media.write_bytes(b"old fixture")
    original.parent.mkdir(parents=True, exist_ok=True)
    original.write_bytes(b"takeout source")
    with db.connect(p.db) as conn:
        db.upsert_file(
            conn, sha256=hashlib.sha256(b"old fixture").hexdigest(), path=media,
            original_path=original, media_type="photo", size=len(b"old fixture"), source="photos_takeout",
        )

    media.write_bytes(b"new fixture")
    scan_existing_media(p, RunReport(source="test", mode="scan_media"))

    with db.connect(p.db) as conn:
        row = conn.execute("SELECT sha256,source,original_path FROM files WHERE path=?", (str(media),)).fetchone()
    assert row["sha256"] == hashlib.sha256(b"new fixture").hexdigest()
    assert row["source"] == "photos_takeout"
    assert row["original_path"] == str(original)
    assert original.read_bytes() == b"takeout source"


def test_scan_does_not_follow_junction_directories_outside_media_root(tmp_path: Path, monkeypatch):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    linked = p.photos / "linked"
    linked.mkdir()
    media = linked / "photo.jpg"
    media.write_bytes(b"external fixture")
    real_is_junction = Path.is_junction
    monkeypatch.setattr(Path, "is_junction", lambda path: path == linked or real_is_junction(path))

    scan_existing_media(p, RunReport(source="test", mode="scan_media"))

    with db.connect(p.db) as conn:
        assert conn.execute("SELECT COUNT(*) FROM files WHERE path=?", (str(media),)).fetchone()[0] == 0
        assert conn.execute("SELECT COUNT(*) FROM photo_items WHERE path=?", (str(media),)).fetchone()[0] == 0
