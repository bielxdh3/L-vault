import hashlib
import json
from pathlib import Path
from zipfile import ZipFile

from fastapi.testclient import TestClient

from localvault import db
from localvault.auth import set_password
from localvault.config import ensure_directories
from localvault.photos import ingest_photos_takeout
from localvault.reports import RunReport
from localvault.vault_index import cleanup_missing_index_entries
from localvault.viewer import create_app


def test_ingest_photos_takeout_imports_media_to_fotos_vault(tmp_path: Path):
    root = tmp_path / "vault"
    p = ensure_directories(root)
    db.init_db(p.db)
    takeout_dir = p.google_takeout_inbox / "Takeout" / "Fotos"
    takeout_dir.mkdir(parents=True)
    (takeout_dir / "photo.jpg").write_bytes(b"fake jpg")

    report = ingest_photos_takeout(p, RunReport(source="test", mode="takeout"))

    assert report.imported_count == 1
    imported = list(p.photos.rglob("photo.jpg"))
    assert len(imported) == 1
    with db.connect(p.db) as conn:
        row = conn.execute("SELECT path,media_type FROM photo_items").fetchone()
        file_row = conn.execute("SELECT source FROM files").fetchone()
    assert row["media_type"] == "photo"
    assert "vault\\fotos\\imagens" in row["path"]
    assert file_row["source"] == "photos_takeout"


def test_ingest_photos_takeout_skips_duplicates(tmp_path: Path):
    root = tmp_path / "vault"
    p = ensure_directories(root)
    db.init_db(p.db)
    takeout_dir = p.google_takeout_inbox / "Takeout" / "Fotos"
    takeout_dir.mkdir(parents=True)
    (takeout_dir / "photo.jpg").write_bytes(b"same")

    first = ingest_photos_takeout(p, RunReport(source="test", mode="takeout"))
    second = ingest_photos_takeout(p, RunReport(source="test", mode="takeout"))

    assert first.imported_count == 1
    assert second.skipped_duplicates == 1
    assert len(list(p.photos.rglob("photo.jpg"))) == 1


def test_ingest_photos_takeout_dry_run_does_not_reactivate_duplicate(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    takeout_dir = p.google_takeout_inbox / "Takeout" / "Photos"
    takeout_dir.mkdir(parents=True)
    (takeout_dir / "photo.jpg").write_bytes(b"same")
    ingest_photos_takeout(p, RunReport(source="test", mode="takeout"))
    with db.connect(p.db) as conn:
        conn.execute("UPDATE photo_items SET is_available=0")

    report = ingest_photos_takeout(p, RunReport(source="test", mode="takeout"), dry_run=True)

    assert report.skipped_duplicates == 1
    with db.connect(p.db) as conn:
        row = conn.execute("SELECT is_available FROM photo_items").fetchone()
    assert row["is_available"] == 0


def test_ingest_restores_missing_duplicate_and_preserves_gallery_metadata(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    takeout_dir = p.google_takeout_inbox / "Takeout" / "Photos"
    takeout_dir.mkdir(parents=True)
    (takeout_dir / "photo.jpg").write_bytes(b"same photo")
    first = ingest_photos_takeout(p, RunReport(source="test", mode="takeout"))
    assert first.imported_count == 1

    with db.connect(p.db) as conn:
        row = conn.execute("SELECT id,path FROM photo_items").fetchone()
        photo_id, missing_path = row["id"], Path(row["path"])
        conn.execute(
            "UPDATE photo_items SET camera=?,location=? WHERE id=?",
            ("Synthetic Camera", "12.345000,67.890000", photo_id),
        )
    missing_path.unlink()
    assert cleanup_missing_index_entries(p, preserve_photo_items=True) == 1

    set_password(p.root, "test-password")
    client = TestClient(create_app(p.root))
    client.post("/login", data={"password": "test-password"})
    missing_gallery = client.get("/fotos")
    assert missing_gallery.status_code == 200
    assert "Ausente" in missing_gallery.text
    assert "Synthetic Camera" in missing_gallery.text

    restored = ingest_photos_takeout(p, RunReport(source="test", mode="takeout"))

    assert restored.imported_count == 1
    assert restored.skipped_duplicates == 0
    assert missing_path.is_file()
    assert missing_path.read_bytes() == b"same photo"
    with db.connect(p.db) as conn:
        rows = conn.execute("SELECT id,path,is_available,camera,location FROM photo_items").fetchall()
        file_count = conn.execute("SELECT COUNT(*) FROM files WHERE path=?", (str(missing_path),)).fetchone()[0]
    assert len(rows) == 1
    assert rows[0]["id"] == photo_id
    assert rows[0]["path"] == str(missing_path)
    assert rows[0]["is_available"] == 1
    assert rows[0]["camera"] == "Synthetic Camera"
    assert rows[0]["location"] == "12.345000,67.890000"
    assert file_count == 1
    restored_gallery = client.get("/fotos")
    assert "Ausente" not in restored_gallery.text


def test_ingest_photos_takeout_dry_run_counts_media_inside_zip_without_extracting(tmp_path: Path):
    root = tmp_path / "vault"
    p = ensure_directories(root)
    db.init_db(p.db)
    archive = p.google_takeout_inbox / "takeout.zip"
    with ZipFile(archive, "w") as zf:
        zf.writestr("Takeout/Google Photos/photo.jpg", b"fake jpg")

    report = ingest_photos_takeout(p, RunReport(source="test", mode="takeout"), dry_run=True)

    assert report.imported_count == 1
    assert report.storage_added == len(b"fake jpg")
    assert not (p.manual_imports_inbox / "extracted_google_takeout").exists()
    assert not any(p.photos.rglob("*"))
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT COUNT(*) FROM photo_items").fetchone()[0] == 0


def test_ingest_matches_duplicate_index_sidecar_without_mutating_sources(tmp_path: Path):
    from PIL import Image

    root = tmp_path / "vault"
    p = ensure_directories(root)
    db.init_db(p.db)
    takeout_dir = p.google_takeout_inbox / "Takeout" / "Photos"
    takeout_dir.mkdir(parents=True)
    media = takeout_dir / "2025-04-28(3516).jpg"
    sidecar = takeout_dir / "2025-04-28.jpg.supplemental-metadata(3516).json"
    image = Image.new("RGB", (8, 6), "blue")
    exif = Image.Exif()
    exif[36867] = "2024:01:02 03:04:05"
    exif[36881] = "+05:30"
    image.save(media, exif=exif)
    sidecar.write_text(json.dumps({
        "title": media.name,
        "photoTakenTime": {"timestamp": "1600000000"},
        "creationTime": {"timestamp": "1700000000"},
    }), encoding="utf-8")
    source_fingerprints = {
        path: (hashlib.sha256(path.read_bytes()).hexdigest(), path.stat().st_mtime_ns)
        for path in (media, sidecar)
    }

    report = ingest_photos_takeout(p, RunReport(source="test", mode="takeout"))

    assert report.imported_count == 1
    assert all((path.stat().st_mtime_ns, hashlib.sha256(path.read_bytes()).hexdigest()) == (mtime, digest)
               for path, (digest, mtime) in source_fingerprints.items())
    with db.connect(p.db) as conn:
        columns = {row["name"] for row in conn.execute("PRAGMA table_info(photo_items)")}
        assert "capture_time" in columns
        row = conn.execute("SELECT * FROM photo_items").fetchone()
    assert row["capture_time"] == "2020-09-13T12:26:40+00:00"
    assert row["capture_time_source"] == "takeout_photo_taken_time"
    assert row["exif_date"] == "2024-01-02T03:04:05+05:30"
    assert row["capture_time_conflict"] == 1
    assert row["takeout_creation_time"] == "2023-11-14T22:13:20+00:00"
    assert row["imported_at"] != row["capture_time"]
    assert row["sidecar_path"]
    assert (hashlib.sha256(Path(row["path"]).read_bytes()).hexdigest(),
            Path(row["path"]).stat().st_mtime_ns) == source_fingerprints[media]
    assert (hashlib.sha256(Path(row["sidecar_path"]).read_bytes()).hexdigest(),
            Path(row["sidecar_path"]).stat().st_mtime_ns) == source_fingerprints[sidecar]


def test_ingest_reports_ambiguous_sidecars_without_applying_either(tmp_path: Path):
    import json

    from PIL import Image

    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    takeout_dir = p.google_takeout_inbox / "Takeout" / "Photos"
    takeout_dir.mkdir(parents=True)
    media = takeout_dir / "photo.jpg"
    Image.new("RGB", (8, 6), "green").save(media)
    payload = json.dumps({"title": media.name, "photoTakenTime": {"timestamp": "1600000000"}})
    conflicting_payload = json.dumps({"title": media.name, "photoTakenTime": {"timestamp": "1700000000"}})
    (takeout_dir / "photo.jpg.json").write_text(payload, encoding="utf-8")
    (takeout_dir / "photo.jpg.supplemental-metadata.json").write_text(conflicting_payload, encoding="utf-8")

    report = ingest_photos_takeout(p, RunReport(source="test", mode="takeout"))

    with db.connect(p.db) as conn:
        row = conn.execute(
            "SELECT sidecar_path, google_metadata_date, capture_time, capture_time_source "
            "FROM photo_items"
        ).fetchone()
    assert report.imported_count == 1
    assert any("Ambiguous Takeout metadata sidecar" in message for message in report.warnings)
    assert row["sidecar_path"] is None
    assert row["google_metadata_date"] is None
    assert row["capture_time"] is None
    assert row["capture_time_source"] is None
