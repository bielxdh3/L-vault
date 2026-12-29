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


def test_data_clone_preflight_cancel_and_vss_recovery_use_the_provider(monkeypatch, tmp_path):
    calls = []

    class Provider:
        def __init__(self, root):
            assert root == tmp_path

        def preflight(self):
            calls.append("preflight")
            return {"ready": True, "source": {"model": "synthetic-source"}}

        def cancel(self):
            calls.append("cancel")

        def recover_vss(self):
            calls.append("recover-vss")

        def monitor(self):
            return {"state": "cancelled", "phase": "CLEANUP"}

    monkeypatch.setattr(cli, "FirstPartyDataCloneProvider", Provider)
    runner = CliRunner()
    preflight = runner.invoke(cli.app, ["data-clone-preflight", "--root", str(tmp_path)])
    cancelled = runner.invoke(cli.app, ["data-clone-cancel", "--root", str(tmp_path)])
    recovered = runner.invoke(cli.app, ["data-clone-recover-vss", "--root", str(tmp_path)])

    assert preflight.exit_code == 0, preflight.output
    assert json.loads(preflight.output)["ready"] is True
    assert cancelled.exit_code == 0, cancelled.output
    assert recovered.exit_code == 0, recovered.output
    assert calls == ["preflight", "cancel", "recover-vss"]


def test_data_clone_start_without_confirmation_never_calls_the_provider(monkeypatch, tmp_path):
    launched = []

    class Provider:
        def __init__(self, root):
            assert root == tmp_path

        def launch(self, *, confirmation):
            launched.append(confirmation)
            return {"state": "precheck"}

    monkeypatch.setattr(cli, "FirstPartyDataCloneProvider", Provider)
    result = CliRunner().invoke(
        cli.app,
        ["data-clone-start", "--root", str(tmp_path)],
    )

    assert result.exit_code != 0
    assert "confirmation" in result.output.casefold()
    assert launched == []


def test_data_clone_errors_are_localized_for_the_portuguese_interface():
    from localvault.viewer import _safe_clone_error

    class CloneError(Exception):
        def __init__(self, state):
            self.state = state

    assert _safe_clone_error(CloneError("blocked_confirmation")) == (
        "Digite CLONE para autorizar o apagamento do disco Seagate."
    )
    assert _safe_clone_error(CloneError("blocked_cancel_too_late")) == (
        "A preparação do destino já começou; o cancelamento não é mais seguro."
    )
