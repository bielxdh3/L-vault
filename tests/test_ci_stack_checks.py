from pathlib import Path

import yaml


ROOT = Path(__file__).resolve().parents[1]


def test_ci_includes_front4_stacked_base_in_pull_request_filter():
    workflow = yaml.load(
        (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8"),
        Loader=yaml.BaseLoader,
    )

    assert "bielxdh3/lv18-front3-metadata" in workflow["on"]["pull_request"]["branches"]
