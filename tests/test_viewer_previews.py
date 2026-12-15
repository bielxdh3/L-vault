from __future__ import annotations

import hashlib
import io
from pathlib import Path

from fastapi.testclient import TestClient
from PIL import Image

from localvault import db
from localvault.auth import set_password
from localvault.config import ensure_directories
from localvault.viewer import create_app


def _client(tmp_path: Path) -> tuple[TestClient, object]:
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    set_password(p.root, "test-password")
    client = TestClient(create_app(p.root))
    client.post("/login", data={"password": "test-password"})
    return client, p


def _add_item(p, path: Path, media_type: str = "photo") -> int:
    with db.connect(p.db) as conn:
        result = conn.execute(
            "INSERT INTO photo_items (filename,path,media_type,file_size,mime_type,sha256) VALUES (?,?,?,?,?,?)",
            (path.name, str(path), media_type, path.stat().st_size if path.exists() else 0,
             "video/mp4" if media_type == "video" else "image/jpeg",
             hashlib.sha256(path.read_bytes()).hexdigest() if path.exists() else None),
        )
        return int(result.lastrowid)


def _write_photo(path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    Image.new("RGB", (900, 600), (30, 100, 170)).save(path, format="JPEG")


def test_preview_route_requires_the_existing_authenticated_session(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    set_password(p.root, "test-password")
    photo = p.photos / "private.jpg"
    _write_photo(photo)
    item_id = _add_item(p, photo)
    client = TestClient(create_app(p.root))

    response = client.get(f"/preview/{item_id}", headers={"accept": "image/jpeg"})

    assert response.status_code == 401
    assert response.content == b"Authentication required."


def test_authenticated_preview_is_private_and_preserves_original_and_sidecar(tmp_path: Path):
    client, p = _client(tmp_path)
    photo = p.photos / "private.jpg"
    _write_photo(photo)
    sidecar = photo.with_suffix(".json")
    sidecar.write_text('{"gps":"sample-only"}', encoding="utf-8")
    original = photo.read_bytes()
    original_digest = hashlib.sha256(original).hexdigest()
    original_mtime = photo.stat().st_mtime_ns
    sidecar_bytes = sidecar.read_bytes()
    sidecar_mtime = sidecar.stat().st_mtime_ns
    item_id = _add_item(p, photo)

    response = client.get(f"/preview/{item_id}")

    assert response.status_code == 200
    assert response.headers["content-type"] == "image/jpeg"
    assert response.headers["cache-control"] == "private, no-store"
    assert response.headers["x-content-type-options"] == "nosniff"
    with Image.open(io.BytesIO(response.content)) as preview:
        assert preview.format == "JPEG"
        assert preview.width <= 480 and preview.height <= 480
        assert preview.getexif() == {}
    assert photo.read_bytes() == original
    assert hashlib.sha256(photo.read_bytes()).hexdigest() == original_digest
    assert photo.stat().st_mtime_ns == original_mtime
    assert sidecar.read_bytes() == sidecar_bytes
    assert sidecar.stat().st_mtime_ns == sidecar_mtime
    with db.connect(p.db) as conn:
        catalog_digest = conn.execute("SELECT sha256 FROM photo_items WHERE id=?", (item_id,)).fetchone()[0]
    assert catalog_digest == original_digest


def test_preview_route_rejects_missing_items_sources_and_outside_paths(tmp_path: Path):
    client, p = _client(tmp_path)
    missing_source = p.photos / "missing.jpg"
    missing_id = _add_item(p, missing_source)
    outside = tmp_path / "outside.jpg"
    _write_photo(outside)
    outside_id = _add_item(p, outside)

    assert client.get("/preview/999999").status_code == 404
    assert client.get(f"/preview/{missing_id}").status_code == 404
    assert client.get(f"/preview/{outside_id}").status_code == 403


def test_corrupt_and_unsupported_video_sources_return_unavailable_preview(tmp_path: Path, monkeypatch):
    client, p = _client(tmp_path)
    corrupt = p.photos / "corrupt.jpg"
    corrupt.write_bytes(b"not a JPEG")
    corrupt_id = _add_item(p, corrupt)
    video = p.videos / "sample.mp4"
    video.parent.mkdir(parents=True, exist_ok=True)
    video.write_bytes(b"synthetic video")
    video_id = _add_item(p, video, "video")
    monkeypatch.setattr("localvault.previews.shutil.which", lambda _name: None)

    assert client.get(f"/preview/{corrupt_id}").status_code == 415
    assert client.get(f"/preview/{video_id}").status_code == 415


def test_truncated_video_preview_failure_exposes_gallery_fallback(tmp_path: Path, monkeypatch):
    from subprocess import CompletedProcess

    client, p = _client(tmp_path)
    video = p.videos / "truncated.mp4"
    video.parent.mkdir(parents=True, exist_ok=True)
    video.write_bytes(b"\x00\x00\x00\x20ftypisom")
    video_id = _add_item(p, video, "video")
    commands: list[list[str]] = []

    def reject_truncated_video(command, **_kwargs):
        commands.append(command)
        return CompletedProcess(command, 1)

    monkeypatch.setattr("localvault.previews.shutil.which", lambda _name: "ffmpeg")
    monkeypatch.setattr("localvault.previews.subprocess.run", reject_truncated_video)

    preview_response = client.get(f"/preview/{video_id}")

    assert preview_response.status_code == 415
    assert len(commands) == 1
    assert commands[0][commands[0].index("-i") + 1] == str(video)

    gallery_response = client.get("/fotos")

    assert gallery_response.status_code == 200
    assert f'<img src="/preview/{video_id}"' in gallery_response.text
    assert 'class="preview-fallback" role="status" hidden' in gallery_response.text


def test_gallery_requests_preview_tiles_and_keeps_original_viewer_urls(tmp_path: Path):
    client, p = _client(tmp_path)
    photo = p.photos / "photo.jpg"
    _write_photo(photo)
    video = p.videos / "video.mp4"
    video.parent.mkdir(parents=True, exist_ok=True)
    video.write_bytes(b"synthetic video")
    photo_id = _add_item(p, photo)
    video_id = _add_item(p, video, "video")

    response = client.get("/fotos")

    assert response.status_code == 200
    assert f'<img src="/preview/{photo_id}"' in response.text
    assert f'<img src="/preview/{video_id}"' in response.text
    assert response.text.count('data-media-src="/file?path=') == 2
    assert response.text.count('data-media-file="/file?path=') == 2
    assert response.text.count('class="preview-fallback"') == 2
    assert 'data-preview-image' in response.text


def test_gallery_script_shows_unavailable_preview_fallback():
    root = Path(__file__).resolve().parents[1]
    script = (root / "src" / "localvault" / "static" / "media_viewer.js").read_text(encoding="utf-8")

    assert 'querySelectorAll("[data-preview-image]")' in script
    assert 'addEventListener("error"' in script
    assert 'preview-fallback' in script
