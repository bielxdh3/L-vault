from __future__ import annotations

import json

from typer.testing import CliRunner

from localvault import cli


def test_data_clone_status_emits_a_safe_json_snapshot(monkeypatch, tmp_path):
    class Provider:
        def __init__(self, root):
            assert root == tmp_path

        def monitor(self):
            return {
                "state": "ready",
                "phase": "PRECHECK",
                "message": "Clone has not started.",
                "worker_path": "C:/synthetic-private/worker.exe",
                "disk_selector": "synthetic-selector",
            }

    monkeypatch.setattr(cli, "FirstPartyDataCloneProvider", Provider, raising=False)
    result = CliRunner().invoke(
        cli.app,
        ["data-clone-status", "--root", str(tmp_path)],
    )

    assert result.exit_code == 0, result.output
    snapshot = json.loads(result.output)
    assert snapshot["state"] == "ready"
    assert snapshot["message"] == "Clone has not started."
    assert "worker_path" not in snapshot
    assert "disk_selector" not in snapshot


def test_data_clone_start_requires_the_explicit_confirmation(monkeypatch, tmp_path):
    launched = []

    class Provider:
        def __init__(self, root):
            assert root == tmp_path

        def launch(self, *, confirmation):
            launched.append(confirmation)
            if confirmation != "CLONE":
                raise RuntimeError("confirmation was refused")
            return {"state": "precheck"}

        def monitor(self):
            return {"state": "precheck", "phase": "PRECHECK"}

    monkeypatch.setattr(cli, "FirstPartyDataCloneProvider", Provider, raising=False)
    result = CliRunner().invoke(
        cli.app,
        ["data-clone-start", "--root", str(tmp_path), "--confirmation", "CLONE"],
    )

    assert result.exit_code == 0, result.output
    assert launched == ["CLONE"]
    assert json.loads(result.output)["state"] == "precheck"
