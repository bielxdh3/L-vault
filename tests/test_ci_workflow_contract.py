from pathlib import Path

import yaml


ROOT = Path(__file__).resolve().parents[1]


def test_rust_desktop_runner_temp_is_scoped_to_steps():
    workflow = yaml.safe_load(
        (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    )
    desktop = workflow["jobs"]["rust-desktop"]

    assert not any("runner." in str(value) for value in desktop.get("env", {}).values())

    steps = {step.get("name"): step for step in desktop["steps"]}
    for name in ("Check locked desktop build", "Run locked desktop tests"):
        assert steps[name]["env"]["CARGO_TARGET_DIR"] == (
            "${{ runner.temp }}/lvault-desktop-target"
        )
