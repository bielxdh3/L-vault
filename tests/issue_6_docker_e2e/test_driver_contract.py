from pathlib import Path
import subprocess

import driver
import yaml


DRIVER = Path(__file__).with_name("driver.py")
RUNNER = Path(__file__).with_name("run.ps1")
COMPOSE = Path(__file__).with_name("compose.yaml")


def test_restore_summary_reports_unlinked_backup_manifest():
    source = DRIVER.read_text(encoding="utf-8")

    assert '"backup_manifest": drill["evidence"]["backup_manifest"]["status"]' in source


def test_docker_runner_streams_plain_build_progress():
    source = RUNNER.read_text(encoding="utf-8")

    assert 'docker compose --progress plain --project-name $project --file compose.yaml build' in source
    assert 'Write-Host $line' in source


def test_driver_reports_failure_reproducibility_and_configured_limit_evidence():
    source = DRIVER.read_text(encoding="utf-8")
    runner = RUNNER.read_text(encoding="utf-8")

    assert '"failure_diagnostics":' in source
    assert '"sample_reproducibility":' in source
    assert '"configured_limits":' in source
    assert '"frequency_gate":' in source
    assert "$baseCommit = '0cb3a29a6e170250a8d0fc55b3125cf6df19e97a'" in runner


def test_cli_progress_identifies_the_active_subprocess(monkeypatch, capsys):
    def complete(*args, **kwargs):
        assert capsys.readouterr().err.strip() == "[issue6-e2e] stage=daily-backup status=started"
        assert args[0] == ["localvault", "daily-backup", "--root", "/e2e/workspace/vault"]
        return subprocess.CompletedProcess(args[0], 0, stdout="", stderr="")

    monkeypatch.setattr(driver.subprocess, "run", complete)

    result = driver._run_cli("daily-backup", "--root", "/e2e/workspace/vault")

    assert result.returncode == 0
    assert capsys.readouterr().err.strip() == "[issue6-e2e] stage=daily-backup status=completed exit_code=0"


def test_workspace_uses_a_bounded_ephemeral_filesystem():
    compose = yaml.safe_load(COMPOSE.read_text(encoding="utf-8"))
    service = compose["services"]["issue6-e2e"]

    assert "/e2e/workspace:rw,noexec,nosuid,size=256m" in service["tmpfs"]
    assert all(volume.get("target") != "/e2e/workspace" for volume in service["volumes"])
    assert "workspace" not in compose.get("volumes", {})
