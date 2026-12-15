from pathlib import Path
import tomllib

from packaging.requirements import Requirement
from packaging.version import Version


ROOT = Path(__file__).resolve().parents[1]


def test_opentelemetry_api_constraints_exclude_regressed_release():
    project = tomllib.loads(
        (ROOT / "pyproject.toml").read_text(encoding="utf-8")
    )
    project_dependencies = project["project"]["dependencies"]
    requirements = [
        Requirement(line)
        for line in (ROOT / "requirements.txt").read_text(encoding="utf-8").splitlines()
        if line.strip() and not line.lstrip().startswith("#")
    ]
    otel_requirements = [
        Requirement(line)
        for line in project_dependencies
        if Requirement(line).name == "opentelemetry-api"
    ] + [requirement for requirement in requirements if requirement.name == "opentelemetry-api"]

    assert len(otel_requirements) == 2
    assert otel_requirements[0].specifier == otel_requirements[1].specifier
    for requirement in otel_requirements:
        assert Version("1.45.2") in requirement.specifier
        assert Version("1.46.0") not in requirement.specifier
        assert Version("1.46.1") in requirement.specifier
