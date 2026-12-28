import subprocess
from pathlib import Path

import pytest
import yaml
from typer.testing import CliRunner

from localvault.cli import app
from localvault.config import ensure_directories
from localvault.scheduler import generate_schedule_files


def test_schedule_uses_daily_backup_and_start_when_available(tmp_path: Path):
    root = tmp_path / "vault"
    p = ensure_directories(root)
    (p.config / "config.yaml").write_text(yaml.safe_dump({
        "automation": {
            "tasks": {
                "daily_backup": {
                    "enabled": True,
                    "name": "Daily Backup",
                    "command": "daily-backup",
                    "frequency": "daily",
                    "time": "02:00",
                    "days": [],
                },
                "verify_weekly": {
                    "enabled": True,
                    "name": "Verify Weekly",
                    "command": "verify",
                    "frequency": "weekly",
                    "time": "04:00",
                    "days": ["Sunday"],
                },
                "weekly_takeout": {
                    "enabled": True,
                    "name": "Weekly Takeout Import",
                    "command": "auto-takeout",
                    "frequency": "weekly",
                    "time": "03:00",
                    "days": ["Sunday"],
                },
            }
        }
    }), encoding="utf-8")

    files = generate_schedule_files(p)
    install = files.install.read_text(encoding="utf-8")
    assert "LocalVault Daily Backup" in install
    assert 'Command="daily-backup"' in install
    assert "LocalVault Weekly Takeout Import" in install
    assert 'Command="auto-takeout"' in install
    assert 'Frequency="Weekly"' in install
    assert "-StartWhenAvailable" in install
    assert "-RunLevel Highest" in install
    assert "LocalVault Gmail API Daily" not in install


def test_restore_drill_schedule_is_opt_in_and_uses_configured_bounds(tmp_path: Path):
    root = tmp_path / "vault"
    p = ensure_directories(root)

    files = generate_schedule_files(p)
    default_install = files.install.read_text(encoding="utf-8")
    assert 'Command="recovery-drill --sample-size 20 --max-bytes 1073741824 --frequency weekly"' in default_install
    assert 'Enabled=$false' in default_install

    (p.config / "config.yaml").write_text(yaml.safe_dump({
        "automation": {
            "tasks": {
                "restore_drill": {
                    "enabled": True,
                    "sample_size": 12,
                    "name": "Weekly Restore Drill",
                    "command": "recovery-drill --sample-size 12 --max-bytes 536870912 --frequency weekly",
                    "frequency": "weekly",
                    "time": "05:00",
                    "days": ["Sunday"],
                }
            }
        }
    }), encoding="utf-8")
    files = generate_schedule_files(p)
    configured_install = files.install.read_text(encoding="utf-8")

    assert 'FullName="LocalVault Weekly Restore Drill"' in configured_install
    assert 'Command="recovery-drill --sample-size 12 --max-bytes 536870912 --frequency weekly"' in configured_install
    assert 'Frequency="Weekly"' in configured_install
    assert 'Enabled=$true' in configured_install


def test_scripts_skip_the_prompt_only_when_asked_to(tmp_path: Path):
    files = generate_schedule_files(ensure_directories(tmp_path))

    for script in (files.install, files.remove):
        text = script.read_text(encoding="utf-8")
        assert text.startswith("param([switch]$Yes)\n")
        assert "if (-not $Yes) {" in text


@pytest.mark.parametrize("command", ["schedule-install", "schedule-remove"])
@pytest.mark.parametrize("flags, expected", [([], ()), (["--yes"], ("-Yes",))])
def test_schedule_commands_forward_the_confirmation(tmp_path: Path, monkeypatch, command, flags, expected):
    calls = []

    def fake(path, *args):
        calls.append(args)
        return subprocess.CompletedProcess([], 0)

    monkeypatch.setattr("localvault.cli.run_powershell_script", fake)

    result = CliRunner().invoke(app, [command, "--root", str(tmp_path), *flags])

    assert result.exit_code == 0, result.output
    assert calls == [expected]


def test_a_failed_removal_stops_the_script_before_it_reports_success(tmp_path: Path):
    files = generate_schedule_files(ensure_directories(tmp_path))

    for script in (files.remove, files.list_tasks):
        text = script.read_text(encoding="utf-8")
        stop = text.index('$ErrorActionPreference = "Stop"')
        assert stop < text.index("Get-ScheduledTask")


def test_schedule_list_fails_when_windows_refuses_the_query(tmp_path: Path, monkeypatch):
    commands = []

    def fake(args, **kwargs):
        commands.append(args[-1])
        return subprocess.CompletedProcess(args, 1, "", "synthetic refusal")

    monkeypatch.setattr("localvault.scheduler.subprocess.run", fake)

    result = CliRunner().invoke(app, ["schedule-list", "--root", str(tmp_path)])

    assert result.exit_code == 1, result.output
    assert "synthetic refusal" in result.output
    assert commands[0].startswith("$ErrorActionPreference = 'Stop'; ")
