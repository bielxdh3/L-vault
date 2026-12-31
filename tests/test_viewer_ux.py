import json
from datetime import datetime, timezone
from pathlib import Path

from fastapi.testclient import TestClient
import pytest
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


def test_dashboard_displays_advisory_score_unknowns_deductions_and_replica_freshness(tmp_path: Path, monkeypatch):
    client, _p = _client(tmp_path)
    monkeypatch.setattr("localvault.health.replica_status", lambda _p: {"status": "completed", "configured": True})

    response = client.get("/")

    assert response.status_code == 200
    for marker in (
        "Centro de recuperacao",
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
        "replica_timestamp_missing",
        "nao e inferida a existencia nem o dominio fisico",
    ):
        assert marker in response.text


def test_dashboard_scores_explicit_copy_domains_and_shows_their_evidence(tmp_path: Path):
    client, p = _client(tmp_path)
    finished_at = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    (p.config / "config.yaml").write_text(
        yaml.safe_dump({
            "backup_topology": {
                "copies": [
                    {
                        "copy_id": "vault",
                        "failure_domain": "workstation-disk",
                        "media_type": "internal-disk",
                        "off_device": False,
                        "off_site": False,
                        "evidence_source": "local_vault",
                    },
                    {
                        "copy_id": "archive",
                        "failure_domain": "cloud-account",
                        "media_type": "object-storage",
                        "off_device": True,
                        "off_site": True,
                    },
                ]
            }
        }),
        encoding="utf-8",
    )
    with db.connect(p.db) as conn:
        daily_id = _insert_run(conn, "localvault", "daily_backup", "ok", finished_at, finished_at)
        conn.execute(
            "INSERT INTO backup_manifests (run_id,payload,sha256) VALUES (?,?,?)",
            (daily_id, "{}", "fixture-digest"),
        )
        _insert_run(conn, "vault", "verify_full", "ok", finished_at, finished_at)

    response = client.get("/")

    assert response.status_code == 200
    assert "Topologia de copias declarada" in response.text
    assert "workstation-disk" in response.text
    assert "cloud-account" in response.text
    assert "Cofre local" in response.text
    assert "Backup: Atual; concluido em" in response.text
    assert "Integridade: Atual; verificacao em" in response.text
    assert "Alcance: Alcancavel" in response.text
    assert "26 / 30 pontos" in response.text
    assert "7 / 20 pontos" in response.text

    from typer.testing import CliRunner
    from localvault.cli import app as cli_app

    result = CliRunner().invoke(
        cli_app,
        ["dashboard-resilience", "--root", str(p.root)],
    )

    assert result.exit_code == 0, result.output
    payload = json.loads(result.output)
    assert payload["schema"] == 2
    assert payload["score"] == 33
    assert payload["topology"] == {"score": 26, "max_score": 30}
    assert payload["backup_evidence"] == {"score": 7, "max_score": 20}
    assert payload["restore_evidence"] == {"score": 0, "max_score": 50}
    assert payload["independent_copy_count"] == 2
    assert [row["copy_id"] for row in payload["copies"]] == ["vault", "archive"]
    assert any(item["factor"] == "restore_status" for item in payload["deductions"])
    assert "synthetic-password" not in result.output
    assert "auth.json" not in result.output


def test_dashboard_reports_invalid_topology_configuration(tmp_path: Path):
    client, p = _client(tmp_path)
    (p.config / "config.yaml").write_text(
        yaml.safe_dump({
            "backup_topology": {
                "copies": [{"copy_id": "vault", "off_device": "false"}]
            }
        }),
        encoding="utf-8",
    )

    response = client.get("/")

    assert response.status_code == 200
    assert "off_device must be true, false, or omitted" in response.text
    assert "Correct backup_topology in the vault config.yaml" in response.text
    assert "0 / 30 pontos" in response.text


def test_dashboard_escapes_declared_topology_labels(tmp_path: Path):
    client, p = _client(tmp_path)
    (p.config / "config.yaml").write_text(
        yaml.safe_dump({
            "backup_topology": {
                "copies": [
                    {
                        "copy_id": "<img src=x onerror=alert(1)>",
                        "failure_domain": "disk-a",
                    }
                ]
            }
        }),
        encoding="utf-8",
    )

    response = client.get("/")

    assert response.status_code == 200
    assert "&lt;img src=x onerror=alert(1)&gt;" in response.text
    assert "<img src=x onerror=alert(1)>" not in response.text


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
    assert "Centro de recuperacao" in response.text
    assert "Falhou" in response.text


def test_dashboard_does_not_count_a_synthetic_restore_run_as_real_restore_evidence(tmp_path: Path):
    client, p = _client(tmp_path)
    with db.connect(p.db) as conn:
        conn.execute(
            "INSERT INTO backup_runs (source,mode,started_at,finished_at,status) VALUES (?,?,?,?,?)",
            ("synthetic", "recovery", "2026-12-04T00:00:00+00:00", "2026-12-04T00:00:00+00:00", "ok"),
        )

    response = client.get("/")

    assert response.status_code == 200
    assert "Ultimo teste sintetico de recuperacao" in response.text
    assert "2026-12-04T00:00:00+00:00" in response.text
    assert "Evidencia de restauracao" in response.text
    assert "0 / 50 pontos" in response.text
    assert "Restore-drill status is missing or unknown" in response.text
    assert "teste sintetico, nao evidencia de restauracao real" in response.text


def _insert_run(conn, source: str, mode: str, status: str, started_at: str, finished_at: str | None):
    cursor = conn.execute(
        "INSERT INTO backup_runs (source,mode,started_at,finished_at,status) VALUES (?,?,?,?,?)",
        (source, mode, started_at, finished_at, status),
    )
    return int(cursor.lastrowid)


def test_dashboard_shows_independent_recovery_sources_and_capacity(tmp_path: Path, monkeypatch):
    client, p = _client(tmp_path)
    finished_at = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    config = p.config / "config.yaml"
    config.write_text(yaml.safe_dump({"safety": {"minimum_free_gb": 999999}}), encoding="utf-8")
    digest = "a" * 64
    monkeypatch.setattr(
        "localvault.health.replica_status",
        lambda _p: {
            "status": "completed",
            "configured": True,
            "schema_version": 2,
            "manifest_sha256": digest,
            "manifest_verification": {"status": "verified", "manifest_sha256": digest},
            "manifest": {"operation": {"completed_at": finished_at}},
        },
    )
    with db.connect(p.db) as conn:
        daily_id = _insert_run(conn, "localvault", "daily_backup", "ok", finished_at, finished_at)
        conn.execute("INSERT INTO backup_manifests (run_id,payload,sha256) VALUES (?,?,?)", (daily_id, "{}", "hash"))
        _insert_run(conn, "vault", "verify_full", "ok", finished_at, finished_at)

    response = client.get("/")

    assert response.status_code == 200
    assert "Backup diario de Gmail, fotos e Takeout" in response.text
    assert "Verificacao integral" in response.text
    assert "Replica" in response.text
    assert "Teste de restauracao real" in response.text
    assert "backup_runs + backup_manifests.run_id" in response.text
    details_start = response.text.index('<details class="recovery-details">')
    assert "backup_runs + backup_manifests.run_id" not in response.text[:details_start]
    assert finished_at in response.text
    assert "idade:" in response.text.casefold() and " dias" in response.text.casefold()
    assert "idade: nao disponivel" in response.text.casefold()
    assert "Espaco livre" in response.text
    assert "Minimo configurado" in response.text
    assert "Abaixo do minimo configurado" in response.text
    assert "Sem evidencia duravel de restauracao" in response.text
    for href in ("/backups", "/control", "/replica", "/restore"):
        assert response.text.count(f'href="{href}"') >= 2


def _write_restore_drill_fixture(p, *, status: str, synthetic: bool, failures=None):
    evidence_dir = p.reports / "restore-drills"
    evidence_dir.mkdir(exist_ok=True)
    record = {
        "schema": 1,
        "status": status,
        "finished_at_utc": datetime.now(timezone.utc).isoformat(),
        "selected_sample": {"count": 2, "items": []},
        "fixture": {"synthetic": synthetic, "temporary": True, "bounded": True, "real_backup": not synthetic},
        "evidence": {"synthetic": synthetic, "persisted": True, "run_id": "fixture-run"},
        "failures": failures or [],
    }
    (evidence_dir / "restore-drill-fixture-run.json").write_text(json.dumps(record), encoding="utf-8")


def test_dashboard_consumes_durable_restore_drill_evidence_in_details(tmp_path: Path):
    client, p = _client(tmp_path)
    _write_restore_drill_fixture(p, status="passed", synthetic=False)

    response = client.get("/")

    assert response.status_code == 200
    details_start = response.text.index('<details class="recovery-details">')
    assert "Teste de restauracao real" in response.text[:details_start]
    assert "Atual" in response.text[:details_start]
    assert "Restore drill: passed; 2 arquivo(s) verificado(s)." in response.text[details_start:]
    assert "50 / 50 pontos" in response.text[details_start:]


@pytest.mark.parametrize("status", ["passed", "failed"])
def test_dashboard_never_presents_synthetic_restore_drill_as_real(tmp_path: Path, status: str):
    client, p = _client(tmp_path)
    _write_restore_drill_fixture(p, status=status, synthetic=True)

    response = client.get("/")

    assert response.status_code == 200
    details_start = response.text.index('<details class="recovery-details">')
    dashboard = response.text
    assert 'recovery-state-unknown' in dashboard[:details_start]
    assert "0 / 50 pontos" in dashboard[details_start:]
    assert "Restore drill: passed; 2 arquivo(s) verificado(s)." not in dashboard
    assert "Restore drill: failed" not in dashboard
    assert "Restore drill: unknown; resultados sinteticos nao contam como restauracao real." in dashboard[details_start:]


def test_dashboard_sanitizes_real_restore_drill_failure_details(tmp_path: Path):
    client, p = _client(tmp_path)
    _write_restore_drill_fixture(
        p,
        status="failed",
        synthetic=False,
        failures=[{"stage": "restore", "file_class": "photo", "item_path": "private-photo.jpg", "error": "copy failed"}],
    )

    response = client.get("/")

    assert response.status_code == 200
    details_start = response.text.index('<details class="recovery-details">')
    dashboard = response.text[details_start:]
    assert "Restore drill: failed. Failed stage: restore (photo)." in dashboard
    assert "private-photo.jpg" not in dashboard
    assert "copy failed" not in dashboard


def test_dashboard_separates_incomplete_runs_and_synthetic_restore_tests(tmp_path: Path):
    client, p = _client(tmp_path)
    finished_at = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    with db.connect(p.db) as conn:
        for status in ("running", "warning", "failed", "interrupted"):
            _insert_run(conn, "localvault", f"{status}_backup", status, finished_at, None if status == "running" else finished_at)
        _insert_run(conn, "synthetic", "recovery", "ok", finished_at, finished_at)

    response = client.get("/")

    assert response.status_code == 200
    for status in ("running", "warning", "failed", "interrupted"):
        assert status in response.text
    assert finished_at in response.text
    assert "teste sintetico" in response.text.casefold()
    assert "Sem evidencia duravel de restauracao" in response.text


def test_dashboard_resilience_cli_exposes_recovery_center_evidence(tmp_path: Path, monkeypatch):
    _client(tmp_path)
    p = ensure_directories(tmp_path / "vault")
    finished_at = datetime.now(timezone.utc).replace(microsecond=0).isoformat()
    config = p.config / "config.yaml"
    config.write_text(yaml.safe_dump({"safety": {"minimum_free_gb": 999999}}), encoding="utf-8")
    digest = "a" * 64
    monkeypatch.setattr(
        "localvault.health.replica_status",
        lambda _p: {
            "status": "completed",
            "configured": True,
            "schema_version": 2,
            "manifest_sha256": digest,
            "manifest_verification": {"status": "verified", "manifest_sha256": digest},
            "manifest": {"operation": {"completed_at": finished_at}},
        },
    )
    _write_restore_drill_fixture(
        p,
        status="failed",
        synthetic=False,
        failures=[{"stage": "restore", "file_class": "photo", "item_path": "private-photo.jpg", "error": "copy failed"}],
    )
    with db.connect(p.db) as conn:
        daily_id = _insert_run(conn, "localvault", "daily_backup", "ok", finished_at, finished_at)
        conn.execute("INSERT INTO backup_manifests (run_id,payload,sha256) VALUES (?,?,?)", (daily_id, "{}", "hash"))
        _insert_run(conn, "vault", "verify_full", "ok", finished_at, finished_at)
        _insert_run(conn, "localvault", "failed_backup", "failed", finished_at, finished_at)
        _insert_run(conn, "synthetic", "recovery", "ok", finished_at, finished_at)

    from typer.testing import CliRunner
    from localvault.cli import app as cli_app

    result = CliRunner().invoke(
        cli_app,
        ["dashboard-resilience", "--root", str(p.root)],
    )

    assert result.exit_code == 0, result.output
    payload = json.loads(result.output)
    assert payload["schema"] == 2
    recovery = payload["recovery"]
    assert recovery["freshness"]["healthy"] is False
    sources = recovery["freshness"]["sources"]
    assert list(sources) == ["daily_backup", "full_verification", "replica", "restore_drill"]
    assert sources["daily_backup"]["status"] == "current"
    assert sources["daily_backup"]["evidence_source"] == "backup_runs + backup_manifests.run_id"
    assert sources["daily_backup"]["age_days"] is not None
    assert sources["full_verification"]["status"] == "current"
    assert sources["replica"]["status"] == "current"
    assert sources["restore_drill"]["status"] == "failed"
    assert recovery["freshness"]["gaps"] == [
        {"source": "restore_drill", "status": "failed", "reason": "restore_drill_failed"}
    ]
    assert "evidence" not in sources["daily_backup"]
    assert recovery["filesystem"]["low_space"] is True
    assert recovery["filesystem"]["minimum_free_bytes"] == int(999999 * 1024 ** 3)
    assert recovery["minimum_free_gb"] == 999999.0
    assert recovery["stale_interrupted_run_count"] == 0
    assert recovery["incomplete_runs"] == [
        {
            "source": "localvault",
            "mode": "failed_backup",
            "status": "failed",
            "started_at": finished_at,
            "finished_at": finished_at,
            "failed_count": 0,
        }
    ]
    assert recovery["latest_synthetic_test"] == {"status": "ok", "finished_at": finished_at}
    assert recovery["restore_drill"] == {
        "status": "failed",
        "verified_count": 0,
        "failure_summary": "Failed stage: restore (photo)",
        "synthetic": False,
    }
    assert "private-photo.jpg" not in result.output
    assert "copy failed" not in result.output


def test_dashboard_resilience_cli_never_reports_synthetic_restore_as_real(tmp_path: Path):
    _client(tmp_path)
    p = ensure_directories(tmp_path / "vault")
    _write_restore_drill_fixture(p, status="passed", synthetic=True)

    from typer.testing import CliRunner
    from localvault.cli import app as cli_app

    result = CliRunner().invoke(
        cli_app,
        ["dashboard-resilience", "--root", str(p.root)],
    )

    assert result.exit_code == 0, result.output
    recovery = json.loads(result.output)["recovery"]
    assert recovery["freshness"]["sources"]["restore_drill"]["status"] == "unknown"
    assert recovery["freshness"]["sources"]["restore_drill"]["evidence_source"] == "synthetic recovery-test output"
    assert recovery["restore_drill"] == {
        "status": "unknown",
        "verified_count": 0,
        "failure_summary": None,
        "synthetic": True,
    }
