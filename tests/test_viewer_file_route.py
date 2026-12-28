import os
import re
from pathlib import Path
from types import SimpleNamespace

import pytest
from fastapi.responses import PlainTextResponse
from fastapi.testclient import TestClient

from localvault import db
from localvault.config import ensure_directories
from localvault.auth import set_password
from localvault.viewer import create_app


def test_file_route_only_serves_files_inside_vault(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    vault_file = p.root / "vault" / "sample.txt"
    vault_file.parent.mkdir(parents=True, exist_ok=True)
    vault_file.write_text("ok", encoding="utf-8")
    config_file = p.config / "token.json"
    config_file.parent.mkdir(parents=True, exist_ok=True)
    config_file.write_text("secret", encoding="utf-8")
    set_password(p.root, "test-password")
    client = TestClient(create_app(p.root))
    client.post("/login", data={"password": "test-password"})

    allowed = client.get("/file", params={"path": str(vault_file)})
    blocked = client.get("/file", params={"path": str(config_file)})
    missing = client.get("/file", params={"path": str(p.root / "vault" / "missing.txt")})

    assert allowed.status_code == 200
    assert allowed.text == "ok"
    assert blocked.status_code == 403
    assert missing.status_code == 404


def test_file_route_uses_abspath_value_checked_at_filesystem_boundary(monkeypatch, tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    vault_file = p.photos / "synthetic.txt"
    vault_file.write_text("ok", encoding="utf-8")
    nested = vault_file.parent / "nested"
    nested.mkdir()
    noncanonical = nested / ".." / vault_file.name
    set_password(p.root, "test-password")
    client = TestClient(create_app(p.root))
    client.post("/login", data={"password": "test-password"})
    monkeypatch.setattr("localvault.viewer.safe_vault_path", lambda *_args, **_kwargs: noncanonical)
    monkeypatch.setattr("localvault.viewer.os.path.realpath", lambda value: os.fspath(value))
    monkeypatch.setattr(
        "localvault.viewer.FileResponse",
        lambda path: PlainTextResponse(os.fspath(path)),
    )

    response = client.get("/file", params={"path": str(noncanonical)})

    assert response.status_code == 200
    assert response.text == os.path.abspath(os.fspath(noncanonical))


def test_file_route_accepts_configured_root_symlink_alias(tmp_path: Path):
    actual_root = tmp_path / "actual-vault"
    ensure_directories(actual_root)
    alias_root = tmp_path / "vault-alias"
    try:
        alias_root.symlink_to(actual_root, target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"symlink creation is unavailable: {exc}")

    p = ensure_directories(alias_root)
    db.init_db(p.db)
    vault_file = p.root / "vault" / "alias-file.txt"
    vault_file.write_text("alias works", encoding="utf-8")
    set_password(p.root, "test-password")
    client = TestClient(create_app(p.root))
    client.post("/login", data={"password": "test-password"})

    response = client.get("/file", params={"path": str(vault_file)})

    assert response.status_code == 200
    assert response.text == "alias works"


def test_dashboard_links_round_trip_through_configured_root_alias(tmp_path: Path, monkeypatch):
    actual_root = tmp_path / "actual-vault"
    ensure_directories(actual_root)
    alias_root = tmp_path / "vault-alias"
    try:
        alias_root.symlink_to(actual_root, target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"symlink creation is unavailable: {exc}")

    p = ensure_directories(alias_root)
    db.init_db(p.db)
    photo = p.photos / "synthetic alias.jpg"
    photo.write_bytes(b"alias round trip")
    original_catalog_path = str(photo)
    with db.connect(p.db) as conn:
        db.upsert_file(conn, sha256="alias-round-trip", path=photo, media_type="photo", mime_type="image/jpeg", size=16, source="photos_takeout")
    set_password(p.root, "test-password")
    opened = []
    monkeypatch.setattr("localvault.vault_index.subprocess", SimpleNamespace(Popen=lambda command: opened.append(command)))
    client = TestClient(create_app(p.root))
    client.post("/login", data={"password": "test-password"})
    page = client.get("/")
    csrf = re.search(r'name="csrf_token" value="([^"]+)"', page.text).group(1)
    file_link = re.search(r'href="(/file\?path=[^"]+)"', page.text).group(1)
    open_link = re.search(r'action="(/actions/open-folder\?path=[^"]+)"', page.text).group(1)
    delete_link = re.search(r'action="(/actions/delete-file\?path=[^"]+)"', page.text).group(1)

    file_response = client.get(file_link)
    open_response = client.post(open_link, data={"csrf_token": csrf}, follow_redirects=False)
    delete_response = client.post(delete_link, data={"csrf_token": csrf}, follow_redirects=False)

    assert file_response.status_code == 200
    assert file_response.content == b"alias round trip"
    assert open_response.status_code == 303
    if os.name == "nt":
        assert opened == [["explorer.exe", f"/select,{photo.resolve()}"]]
    else:
        assert opened == []
    assert delete_response.status_code == 303
    assert not photo.exists()
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT COUNT(*) FROM files WHERE path=?", (original_catalog_path,)).fetchone()[0] == 0


def test_gmail_delete_confirmation_explains_related_email_files(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    message_file = p.gmail_messages / "message.eml"
    message_file.write_bytes(b"From: sender@example.test\n\nbody")
    with db.connect(p.db) as conn:
        conn.execute(
            "INSERT INTO gmail_messages (gmail_id,subject,eml_path) VALUES (?,?,?)",
            ("synthetic-message", "Synthetic", str(message_file)),
        )
        conn.execute(
            "INSERT INTO files (sha256,path,media_type,size,source) VALUES (?,?,?,?,?)",
            ("synthetic-message", str(message_file), "email", message_file.stat().st_size, "gmail_api"),
        )
    set_password(p.root, "test-password")
    client = TestClient(create_app(p.root))
    client.post("/login", data={"password": "test-password"})

    listing = client.get("/gmail")
    detail = client.get("/gmail/1")
    dashboard = client.get("/")

    disclosure = "texto, o HTML guardado e anexos não compartilhados"
    assert disclosure in listing.text
    assert disclosure in detail.text
    assert disclosure in dashboard.text


def test_delete_route_reports_remaining_files_after_partial_delete(tmp_path: Path, monkeypatch):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    set_password(p.root, "test-password")
    client = TestClient(create_app(p.root))
    client.post("/login", data={"password": "test-password"})
    csrf = re.search(r'name="csrf_token" value="([^"]+)"', client.get("/").text).group(1)
    remaining = str(p.gmail_attachments / "locked.txt")

    def fail_delete(_paths, _path):
        raise OSError(f"Remaining files: {remaining}")

    monkeypatch.setattr("localvault.viewer.delete_local_file_and_index", fail_delete)

    response = client.post(
        "/actions/delete-file",
        params={"path": str(p.gmail_messages / "message.eml")},
        data={"csrf_token": csrf},
        follow_redirects=False,
    )

    assert response.status_code == 409
    assert remaining in response.json()["detail"]
