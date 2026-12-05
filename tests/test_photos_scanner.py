from pathlib import Path

from localvault import db
from localvault.config import ensure_directories
from localvault.photos import scan_existing_media
from localvault.reports import RunReport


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
