import json
from datetime import datetime, timezone
from pathlib import Path

from fastapi.testclient import TestClient
import yaml

from localvault import db
from localvault.auth import set_password
from localvault.config import ensure_directories
from localvault.replica import MANIFEST_NAME
from localvault.viewer import create_app


def _client(tmp_path: Path) -> tuple[TestClient, object]:
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    set_password(p.root, "synthetic-password")
    client = TestClient(create_app(p.root))
    assert client.post("/login", data={"password": "synthetic-password"}, follow_redirects=False).status_code == 303
    return client, p


def test_navigation_exposes_phase_surfaces_and_accessible_status(tmp_path: Path):
    client, _p = _client(tmp_path)

    response = client.get("/")

    assert response.status_code == 200
    for href in ("/gmail", "/fotos", "/backups", "/reports", "/setup", "/restore", "/replica"):
        assert f'href="{href}"' in response.text
    assert 'aria-label="NavegaÃ§Ã£o principal"' in response.text
    assert 'lang="pt-BR"' in response.text


def test_setup_restore_and_replica_pages_are_read_only_and_secret_safe(tmp_path: Path):
    client, p = _client(tmp_path)
    before = p.db.stat().st_mtime_ns

    pages = {
        "/setup": "Configurado",
        "/restore": "DisponÃ­vel pela CLI",
        "/replica": "NÃ£o configurada",
    }
    for path, marker in pages.items():
        response = client.get(path)
        assert response.status_code == 200
        assert marker in response.text
        assert "synthetic-password" not in response.text
        assert "auth.json" not in response.text

    assert p.db.stat().st_mtime_ns == before
    assert list(p.logs.iterdir()) == []

def test_empty_states_are_explicit_and_get_does_not_start_backup(tmp_path: Path):
    client, p = _client(tmp_path)

    for path, marker in (("/gmail", "Nenhum e-mail"), ("/fotos", "Nenhuma foto"), ("/backups", "Nenhuma execuÃ§Ã£o"), ("/reports", "Nenhuma execuÃ§Ã£o")):
        response = client.get(path)
        assert response.status_code == 200
        assert marker in response.text

    assert client.get("/dashboard/backup-now", follow_redirects=False).status_code == 303
    assert list(p.logs.iterdir()) == []


def test_dashboard_displays_advisory_score_unknowns_deductions_and_raw_replica_status(tmp_path: Path, monkeypatch):
    client, _p = _client(tmp_path)
    monkeypatch.setattr("localvault.viewer.replica_status", lambda _p: {"status": "completed", "configured": True})

    response = client.get("/")

    assert response.status_code == 200
    for marker in (
        "Resiliencia do backup",
        "Pontuacao consultiva: 0 / 100",
        "Topologia",
        "0 / 30 pontos",
        "Evidencia de backup",
        "0 / 20 pontos",
        "Evidencia de restauracao",
        "0 / 50 pontos",
        "Only 0 independent failure domain(s) are identified",
        "Add or identify copies in separate physical failure domains",
        "Restore-drill status is missing or unknown",
        "Run and record a restore drill with an explicit passed or failed result",
        "Manifesto da replica: completed",
        "nao confirma ausencia de copias",
    ):
        assert marker in response.text


def test_dashboard_stays_available_with_invalid_utf8_replica_manifest(tmp_path: Path):
    client, p = _client(tmp_path)
    replica = p.root / "replica"
    replica.mkdir()
    (replica / MANIFEST_NAME).write_bytes(b"\xff")
    (p.config / "config.yaml").write_text(
        yaml.safe_dump({"replica": {"destination": str(replica)}}),
        encoding="utf-8",
    )

    response = client.get("/")

    assert response.status_code == 200
    assert "Resiliencia do backup" in response.text
    assert "Manifesto da replica: incomplete" in response.text


def test_dashboard_does_not_count_a_synthetic_restore_run_as_real_restore_evidence(tmp_path: Path):
    client, p = _client(tmp_path)
    with db.connect(p.db) as conn:
        conn.execute(
            "INSERT INTO backup_runs (source,mode,started_at,finished_at,status) VALUES (?,?,?,?,?)",
            ("synthetic", "recovery", "2026-12-04T00:00:00+00:00", "2026-12-04T00:00:00+00:00", "ok"),
        )

    response = client.get("/")

    assert response.status_code == 200
    assert "synthetic - recovery - ok" in response.text
    assert "Evidencia de restauracao" in response.text
    assert "0 / 50 pontos" in response.text
    assert "Restore-drill status is missing or unknown" in response.text
    assert "Synthetic drills are not proof of real vault recovery." in response.text


def test_dashboard_shows_and_scores_latest_real_restore_drill(tmp_path: Path):
    client, p = _client(tmp_path)
    evidence_dir = p.reports / "restore-drills"
    evidence_dir.mkdir()
    finished = datetime.now(timezone.utc).isoformat()
    (evidence_dir / "restore-drill-1.json").write_text(json.dumps({
        "schema": 1,
        "status": "passed",
        "finished_at_utc": finished,
        "selected_sample": {"count": 2},
        "fixture": {"synthetic": False, "temporary": True, "bounded": True, "real_backup": True},
        "evidence": {"synthetic": False, "persisted": True, "run_id": "fixture-run"},
    }), encoding="utf-8")

    response = client.get("/")

    assert response.status_code == 200
    assert "Evidencia de restauracao" in response.text
    assert "50 / 50 pontos" in response.text
    assert "Restore drill: passed" in response.text
    assert "2 arquivo(s) verificado(s)" in response.text


def test_dashboard_keeps_synthetic_drill_unknown(tmp_path: Path):
    client, p = _client(tmp_path)
    evidence_dir = p.reports / "restore-drills"
    evidence_dir.mkdir()
    (evidence_dir / "restore-drill-1.json").write_text(json.dumps({
        "schema": 1,
        "status": "passed",
        "finished_at_utc": datetime.now(timezone.utc).isoformat(),
        "fixture": {"synthetic": True, "temporary": True, "bounded": True, "real_backup": False},
        "evidence": {"synthetic": True, "persisted": True, "run_id": "fixture-run"},
    }), encoding="utf-8")

    response = client.get("/")

    assert response.status_code == 200
    assert "0 / 50 pontos" in response.text
    assert "Restore drill: unknown" in response.text
    assert "Synthetic drills are not proof of real vault recovery." in response.text


def test_dashboard_displays_real_drill_failure_stage_without_file_paths(tmp_path: Path):
    client, p = _client(tmp_path)
    evidence_dir = p.reports / "restore-drills"
    evidence_dir.mkdir()
    (evidence_dir / "restore-drill-failed.json").write_text(json.dumps({
        "schema": 1,
        "status": "failed",
        "finished_at_utc": datetime.now(timezone.utc).isoformat(),
        "selected_sample": {"count": 1},
        "fixture": {"synthetic": False, "temporary": True, "bounded": True, "real_backup": True},
        "evidence": {"synthetic": False, "persisted": True, "run_id": "fixture-run"},
        "failures": [{"stage": "restore", "file_class": "photo", "item_path": "private-photo.jpg", "error": "copy failed"}],
    }), encoding="utf-8")

    response = client.get("/")

    assert response.status_code == 200
    assert "Restore drill: failed" in response.text
    assert "Failed stage: restore (photo)" in response.text
    assert "arquivo(s) verificado(s)" not in response.text
    assert "private-photo.jpg" not in response.text
