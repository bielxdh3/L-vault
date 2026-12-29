import json
from pathlib import Path

import yaml
from typer.testing import CliRunner

from localvault.auth import load_auth, verify_password
from localvault.cli import app
from localvault.config import load_config


runner = CliRunner()


def test_desktop_settings_update_only_changes_supported_values(tmp_path: Path):
    root = tmp_path / "vault"
    config_dir = root / "config"
    config_dir.mkdir(parents=True)
    config_path = config_dir / "config.yaml"
    config_path.write_text(
        "viewer:\n"
        "  host: 127.0.0.1\n"
        "  port: 8787\n"
        "  page_size: 60\n"
        "gmail:\n"
        "  api_enabled: false\n"
        "  credentials_file: old-client.json\n"
        "  token_file: old-token.json\n"
        "  modify_remote: false\n"
        "source_sync:\n"
        "  enabled: true\n"
        "  google_takeout_sources: [old-source]\n"
        "automation:\n"
        "  task_prefix: LocalVault\n"
        "  tasks:\n"
        "    daily_backup:\n"
        "      enabled: true\n"
        "      name: Daily Backup\n"
        "      command: daily-backup\n"
        "      frequency: daily\n"
        "      time: '02:00'\n"
        "      days: []\n"
        "custom:\n"
        "  retain: this value\n",
        encoding="utf-8",
    )
    payload = {
        "viewer": {
            "host": "localhost",
            "port": 9001,
            "tls_enabled": True,
            "allow_lan": True,
            "tls_certfile": "config/cert.pem",
            "tls_keyfile": "config/key.pem",
        },
        "gmail": {
            "api_enabled": True,
            "credentials_file": "config/new-client.json",
            "token_file": "config/new-token.json",
        },
        "source_sync": {
            "enabled": False,
            "google_takeout_sources": ["C:/Synthetic/Takeout", "D:/Synthetic/Inbox"],
        },
        "automation": {
            "tasks": [
                {
                    "key": "daily_backup",
                    "enabled": False,
                    "name": "Night Backup",
                    "frequency": "weekly",
                    "time": "03:15",
                }
            ]
        },
    }

    result = runner.invoke(
        app,
        ["settings-write", "--root", str(root)],
        input=json.dumps(payload),
    )

    assert result.exit_code == 0, result.output
    config = load_config(root)
    assert config["viewer"]["host"] == "localhost"
    assert config["viewer"]["port"] == 9001
    assert config["viewer"]["tls_enabled"] is True
    assert config["viewer"]["allow_lan"] is True
    assert config["viewer"]["tls_certfile"] == "config/cert.pem"
    assert config["viewer"]["tls_keyfile"] == "config/key.pem"
    assert config["viewer"]["page_size"] == 60
    assert config["gmail"]["api_enabled"] is True
    assert config["gmail"]["credentials_file"] == "config/new-client.json"
    assert config["gmail"]["token_file"] == "config/new-token.json"
    assert config["gmail"]["modify_remote"] is False
    assert config["source_sync"]["enabled"] is False
    assert config["source_sync"]["google_takeout_sources"] == [
        "C:/Synthetic/Takeout",
        "D:/Synthetic/Inbox",
    ]
    task = config["automation"]["tasks"]["daily_backup"]
    assert (task["enabled"], task["name"], task["frequency"], task["time"]) == (
        False,
        "Night Backup",
        "weekly",
        "03:15",
    )
    assert task["command"] == "daily-backup"
    assert task["days"] == []
    assert config["custom"]["retain"] == "this value"
    saved = yaml.safe_load(config_path.read_text(encoding="utf-8"))
    assert "weekly_takeout" in saved["automation"]["tasks"]
    assert saved["automation"]["tasks"]["weekly_takeout"]["command"] == "auto-takeout"


def test_desktop_settings_reject_invalid_or_secret_fields_without_writing(tmp_path: Path):
    root = tmp_path / "vault"
    config_dir = root / "config"
    config_dir.mkdir(parents=True)
    config_path = config_dir / "config.yaml"
    original = "viewer: {host: 127.0.0.1, port: 8787}\n"
    config_path.write_text(original, encoding="utf-8")
    payload = {
        "viewer": {"host": "localhost", "port": 0, "tls_enabled": False, "allow_lan": False},
        "gmail": {
            "api_enabled": False,
            "credentials_file": "client.json",
            "token_file": "token.json",
            "client_secret": "synthetic-secret-that-must-not-be-echoed",
        },
        "source_sync": {"enabled": True, "google_takeout_sources": []},
        "automation": {"tasks": []},
    }

    result = runner.invoke(
        app,
        ["settings-write", "--root", str(root)],
        input=json.dumps(payload),
    )

    assert result.exit_code != 0
    assert "synthetic-secret-that-must-not-be-echoed" not in result.output
    assert config_path.read_text(encoding="utf-8") == original


def test_viewer_password_can_be_set_from_stdin_without_echoing_it(tmp_path: Path):
    password = "synthetic-password-for-desktop-settings"

    result = runner.invoke(
        app,
        ["auth-set-password", "--root", str(tmp_path / "vault"), "--password-stdin"],
        input=f"{password}\n",
    )

    assert result.exit_code == 0, result.output
    assert verify_password(load_auth(tmp_path / "vault"), password)
    assert password not in result.output


def test_empty_viewer_password_from_stdin_does_not_create_a_record(tmp_path: Path):
    root = tmp_path / "vault"

    result = runner.invoke(
        app,
        ["auth-set-password", "--root", str(root), "--password-stdin"],
        input="\n",
    )

    assert result.exit_code != 0
    assert load_auth(root) is None
    assert not (root / "config" / "auth.json").exists()
