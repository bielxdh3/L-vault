import re
from pathlib import Path

import pytest
from fastapi.testclient import TestClient
from typer.testing import CliRunner

from localvault import db
from localvault.auth import set_password
from localvault.cli import app
from localvault.config import ensure_directories
from localvault.locks import BackupLock
from localvault.viewer import create_app


@pytest.mark.parametrize("command, writer", [
    ("sync-sources", "run_source_sync"),
    ("rename-gmail-files", "rename_existing_gmail_files"),
    ("scan-media", "scan_existing_media"),
    ("dedupe", "build_duplicate_report"),
    ("repair-index", "cleanup_missing_index_entries"),
    ("semantic-index", "rebuild_catalog_index"),
])
def test_a_writing_routine_is_refused_while_the_vault_is_locked(tmp_path: Path, monkeypatch, command, writer):
    p = ensure_directories(tmp_path)
    calls = []
    monkeypatch.setattr(f"localvault.cli.{writer}", lambda *args, **kwargs: calls.append(command))

    with BackupLock(p.logs / "localvault_backup.lock"):
        result = CliRunner().invoke(app, [command, "--root", str(tmp_path)])

    assert result.exit_code == 1, result.output
    assert calls == []


@pytest.mark.parametrize("command, writer", [
    ("sync-sources", "run_source_sync"),
    ("repair-index", "cleanup_missing_index_entries"),
])
def test_a_writing_routine_holds_the_vault_lock_while_it_runs(tmp_path: Path, monkeypatch, command, writer):
    p = ensure_directories(tmp_path)
    lock = p.logs / "localvault_backup.lock"
    held = []

    def work(*args, **kwargs):
        held.append(lock.exists())
        return 0

    monkeypatch.setattr(f"localvault.cli.{writer}", work)

    result = CliRunner().invoke(app, [command, "--root", str(tmp_path)])

    assert result.exit_code == 0, result.output
    assert held == [True]
    assert not lock.exists()


@pytest.mark.parametrize("route", ["cleanup-missing", "delete-file"])
def test_the_viewer_does_not_change_a_locked_vault(tmp_path: Path, monkeypatch, route):
    p = ensure_directories(tmp_path)
    db.init_db(p.db)
    set_password(p.root, "test-password")
    target = p.photos / "photo.jpg"
    target.write_bytes(b"synthetic")
    calls = []
    monkeypatch.setattr("localvault.viewer.cleanup_missing_index_entries", lambda *args, **kwargs: calls.append(route))
    client = TestClient(create_app(p.root))
    client.post("/login", data={"password": "test-password"})
    csrf = re.search(r'name="csrf_token" value="([^"]+)"', client.get("/control").text).group(1)
    url = "/maintenance/cleanup-missing" if route == "cleanup-missing" else "/actions/delete-file"
    params = {} if route == "cleanup-missing" else {"path": str(target)}

    with BackupLock(p.logs / "localvault_backup.lock"):
        response = client.post(url, params=params, data={"csrf_token": csrf}, follow_redirects=False)

    assert response.status_code == 409, response.text
    assert calls == []
    assert target.exists()
