from importlib.metadata import version
from pathlib import Path
import tomllib

from fastapi.testclient import TestClient
from packaging.requirements import Requirement
from packaging.version import Version
import pytest

from localvault import db
from localvault.auth import set_password
from localvault.config import ensure_directories
from localvault.viewer import create_app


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


@pytest.mark.skipif(
    Version(version("fastapi")) < Version("0.165.1")
    or not Version("1.46") <= Version(version("opentelemetry-api")) < Version("1.47"),
    reason="requires FastAPI native telemetry with OpenTelemetry API 1.46.x",
)
def test_viewer_request_succeeds_through_fastapi_telemetry(tmp_path: Path):
    # FastAPI 0.165.1 passes logger metadata positionally in request telemetry.
    paths = ensure_directories(tmp_path / "vault")
    db.init_db(paths.db)
    set_password(paths.root, "synthetic-password")

    with TestClient(create_app(paths.root)) as client:
        login = client.post(
            "/login",
            data={"password": "synthetic-password"},
            follow_redirects=False,
        )
        response = client.get("/")

    assert login.status_code == 303
    assert response.status_code == 200
    assert "Backups" in response.text
