from pathlib import Path

from typer.testing import CliRunner

from localvault import db
from localvault.cli import app
from localvault.config import ensure_directories


def _indexed_photo(root: Path):
    p = ensure_directories(root)
    db.init_db(p.db)
    photo = p.photos / "2026" / "photo.jpg"
    photo.parent.mkdir(parents=True, exist_ok=True)
    photo.write_bytes(b"photo")
    with db.connect(p.db) as conn:
        db.upsert_file(conn, sha256="hash", path=photo, media_type="photo", mime_type="image/jpeg", size=5, source="photos_takeout")
    return p, photo


def _rows(p) -> int:
    with db.connect(p.db) as conn:
        return conn.execute("SELECT COUNT(*) FROM files").fetchone()[0]


def test_delete_file_removes_the_file_and_its_index_row(tmp_path: Path):
    p, photo = _indexed_photo(tmp_path)

    result = CliRunner().invoke(app, ["delete-file", "--root", str(tmp_path), "--yes", "--", str(photo)])

    assert result.exit_code == 0, result.output
    assert not photo.exists()
    assert _rows(p) == 0


def test_delete_file_does_nothing_without_confirmation(tmp_path: Path):
    p, photo = _indexed_photo(tmp_path)

    result = CliRunner().invoke(app, ["delete-file", "--root", str(tmp_path), str(photo)], input="n\n")

    assert result.exit_code != 0
    assert photo.exists()
    assert _rows(p) == 1


def test_delete_file_refuses_a_path_outside_the_vault_folder(tmp_path: Path):
    ensure_directories(tmp_path)
    outside = tmp_path / "keep.txt"
    outside.write_text("keep", encoding="utf-8")

    result = CliRunner().invoke(app, ["delete-file", "--root", str(tmp_path), "--yes", str(outside)])

    assert result.exit_code == 1
    assert outside.exists()
