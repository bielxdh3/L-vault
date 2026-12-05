import os
import subprocess
import sys
from pathlib import Path


def test_recovery_frequency_cli_rejects_unknown_choice_before_drill_work():
    source_root = Path(__file__).resolve().parents[1] / "src"
    env = os.environ.copy()
    env["PYTHONPATH"] = os.pathsep.join(
        value for value in (str(source_root), env.get("PYTHONPATH")) if value
    )
    script = """
from typer.testing import CliRunner
from localvault.cli import app

result = CliRunner().invoke(app, ["recovery-test", "--frequency", "hourly"])
assert result.exit_code == 2, (result.exit_code, result.output)
assert "hourly" in result.output
"""

    result = subprocess.run(
        [sys.executable, "-c", script],
        capture_output=True,
        check=False,
        env=env,
        text=True,
    )

    assert result.returncode == 0, result.stderr + result.stdout
