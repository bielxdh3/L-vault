import importlib.util
import os
import queue
import shutil
import subprocess
import threading
import time
from pathlib import Path
from unittest.mock import patch

import pytest
import yaml


ROOT = Path(__file__).resolve().parents[1]
COMPOSE_PATH = ROOT / "tests" / "issue10_docker_e2e.compose.yaml"
DOCKERFILE_PATH = ROOT / "tests" / "issue10_docker_e2e.Dockerfile"
RUNNER_PATH = ROOT / "tests" / "issue10_docker_e2e.py"
GMAIL_STUB_PATH = ROOT / "tests" / "issue10_docker_e2e_sitecustomize.py"


def test_issue10_compose_is_offline_ephemeral_and_uses_read_only_custody_for_verification():
    assert COMPOSE_PATH.is_file()
    compose = yaml.safe_load(COMPOSE_PATH.read_text(encoding="utf-8"))

    assert set(compose["services"]) == {"capture", "verify"}
    assert set(compose["volumes"]) == {"issue10_data"}
    assert compose["services"]["capture"]["command"] == ["capture"]
    assert compose["services"]["verify"]["command"] == ["verify"]
    for service in compose["services"].values():
        assert service["network_mode"] == "none"
        assert service["read_only"] is True
        assert service["privileged"] is False
        assert "/var/run/docker.sock" not in str(service)
        assert [volume["type"] for volume in service["volumes"]] == ["bind", "bind", "bind", "volume"]
        assert service["volumes"][3] == {"type": "volume", "source": "issue10_data", "target": "/data"}

    assert compose["services"]["capture"]["volumes"][1]["target"] == "/control"
    assert compose["services"]["capture"]["volumes"][1]["read_only"] is False
    assert compose["services"]["verify"]["volumes"][1]["read_only"] is True
    assert compose["services"]["capture"]["volumes"][2]["read_only"] is False
    assert compose["services"]["verify"]["volumes"][2]["read_only"] is True
    assert compose["services"]["capture"]["volumes"][3] == compose["services"]["verify"]["volumes"][3]


def test_issue10_image_mountpoint_is_writable_by_the_unprivileged_user():
    dockerfile = DOCKERFILE_PATH.read_text(encoding="utf-8")

    assert "RUN mkdir -p /data && chown 10001:10001 /data" in dockerfile
    assert dockerfile.index("RUN mkdir -p /data && chown 10001:10001 /data") < dockerfile.index("USER 10001:10001")


def test_issue10_image_installs_runtime_dependencies_without_building_project_wheel():
    dockerfile = DOCKERFILE_PATH.read_text(encoding="utf-8")

    assert "PYTHONPATH=/app/src:/app" in dockerfile
    assert "tomllib" in dockerfile
    assert "pip install --no-cache-dir ." not in dockerfile


def test_issue10_offline_fixture_stubs_only_the_gmail_api_adapter():
    assert GMAIL_STUB_PATH.is_file()
    dockerfile = DOCKERFILE_PATH.read_text(encoding="utf-8")
    stub = GMAIL_STUB_PATH.read_text(encoding="utf-8")
    compose = yaml.safe_load(COMPOSE_PATH.read_text(encoding="utf-8"))
    runner = RUNNER_PATH.read_text(encoding="utf-8")

    assert "COPY issue10_docker_e2e_sitecustomize.py /app/sitecustomize.py" in dockerfile
    assert "PYTHONPATH=/app" in dockerfile
    assert compose["services"]["capture"]["environment"]["ISSUE10_E2E_STUB_GMAIL_API"] == "1"
    assert 'os.environ.get("ISSUE10_E2E_STUB_GMAIL_API") == "1"' in stub
    assert "gmail_api._service = _synthetic_gmail_api_service" in stub
    assert 'return {"messages": []}' in stub
    assert 'config["gmail"]["api_enabled"] = True' in runner
    assert 'config["source_sync"]["enabled"] = True' in runner


def test_issue10_synthetic_gmail_api_stub_returns_an_empty_page(monkeypatch):
    monkeypatch.syspath_prepend(str(ROOT / "src"))
    from localvault import gmail_api

    original_service = gmail_api._service
    monkeypatch.setattr(gmail_api, "_service", original_service)
    monkeypatch.setenv("ISSUE10_E2E_STUB_GMAIL_API", "1")
    spec = importlib.util.spec_from_file_location("issue10_docker_e2e_sitecustomize", GMAIL_STUB_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)

    service = gmail_api._service(Path("unused-credentials"), Path("unused-token"))

    assert service.users().messages().list(userId="me").execute() == {"messages": []}


def test_issue10_sanitizer_drops_unallowlisted_paths_and_keeps_actionable_mismatches():
    assert RUNNER_PATH.is_file()
    spec = importlib.util.spec_from_file_location("issue10_docker_e2e", RUNNER_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)

    result = module.sanitized_cli_result(1, {
        "status": "mismatch",
        "run_id": 42,
        "schema_version": 1,
        "sha256": "a" * 64,
        "mismatches": [{"id": 7, "reason": "sha256_mismatch", "path": "/private/path.jpg"}],
        "error": "manifest_digest_mismatch",
        "traceback": "private traceback",
    })

    assert result == {
        "exit_code": 1,
        "status": "mismatch",
        "run_id": 42,
        "schema_version": 1,
        "sha256": "a" * 64,
        "mismatches": [{"id": 7, "reason": "sha256_mismatch"}],
        "error": "manifest_digest_mismatch",
    }


def test_issue10_failure_output_redacts_paths_addresses_and_secrets():
    spec = importlib.util.spec_from_file_location("issue10_docker_e2e", RUNNER_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)

    result = module.sanitized_error_text(
        'Traceback (most recent call last):\n'
        'RuntimeError: backup failed at /data/vault/private.sqlite for owner@example.invalid token=abc123\n'
    )

    assert result == "RuntimeError: backup failed at <path> for <email> token=<redacted>"


def test_issue10_object_mutation_preserves_size_to_exercise_hash_mismatch(tmp_path):
    spec = importlib.util.spec_from_file_location("issue10_docker_e2e", RUNNER_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    target = tmp_path / "synthetic-object.bin"
    original = b"synthetic object for same-size tampering"
    target.write_bytes(original)

    module.mutate_object_without_changing_size(target)

    mutated = target.read_bytes()
    assert len(mutated) == len(original)
    assert mutated != original


def test_issue10_substitution_accepts_any_content_integrity_mismatch():
    spec = importlib.util.spec_from_file_location("issue10_docker_e2e", RUNNER_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)

    module.assert_mismatch_one_of(
        {"status": "failed", "mismatches": [{"id": 7, "reason": "size_mismatch"}]},
        7,
        {"size_mismatch", "sha256_mismatch"},
    )


def test_issue10_substitution_copy_uses_a_fresh_synthetic_path(tmp_path):
    spec = importlib.util.spec_from_file_location("issue10_docker_e2e", RUNNER_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    original_parent = tmp_path / "source-root"
    replacement_parent = tmp_path / "other-source-root"
    original_parent.mkdir()
    replacement_parent.mkdir()
    original_path = original_parent / "original-object.bin"
    source = replacement_parent / "existing-object.bin"
    source.write_bytes(b"another synthetic object")

    substitute = module.prepare_substitution_copy(source, original_path, 7)

    assert substitute != source
    assert substitute.parent == original_parent
    assert substitute.is_file()
    assert substitute.read_bytes() == source.read_bytes()


def test_issue10_failed_cli_summary_keeps_expected_exit_and_sanitized_error():
    spec = importlib.util.spec_from_file_location("issue10_docker_e2e", RUNNER_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    module.COMMANDS.clear()
    completed = subprocess.CompletedProcess(
        args=["python", "-m", "localvault"],
        returncode=1,
        stdout="Status: failed\nFailed: 1\n",
        stderr="RuntimeError: backup failed at /data/vault/private.sqlite for owner@example.invalid token=abc123\n",
    )

    with patch.object(module.subprocess, "run", return_value=completed):
        try:
            module.run_cli("daily-backup", ["daily-backup", "--root", "/data/vault"], expected_exit=0, json_output=False)
        except module.HarnessFailure:
            pass
        else:
            raise AssertionError("unexpected CLI exit should fail the harness")

    assert module.COMMANDS == [{
        "label": "daily-backup",
        "expected_exit_code": 0,
        "exit_code": 1,
        "sanitized_output": {"status": "failed", "failed": 1},
        "sanitized_stderr": "RuntimeError: backup failed at <path> for <email> token=<redacted>",
    }]


def test_issue10_cli_text_result_returns_its_sanitized_output():
    spec = importlib.util.spec_from_file_location("issue10_docker_e2e", RUNNER_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    module.COMMANDS.clear()
    completed = subprocess.CompletedProcess(
        args=["python", "-m", "localvault"],
        returncode=0,
        stdout="Status: warning\nFailed: 1\n",
        stderr="",
    )

    with patch.object(module.subprocess, "run", return_value=completed):
        result = module.run_cli(
            "incomplete-daily-backup",
            ["daily-backup", "--root", "/data/vault"],
            expected_exit=0,
            json_output=False,
        )

    assert result["sanitized_output"] == {"status": "warning", "failed": 1}


def test_issue10_launcher_removes_and_checks_only_its_compose_project():
    launcher = (ROOT / "tests" / "run_issue10_docker_e2e.ps1").read_text(encoding="utf-8")

    assert "down --remove-orphans --volumes" in launcher
    assert 'label=com.docker.compose.project=$projectName' in launcher


def test_issue10_launcher_supports_hosted_non_windows_temp_storage():
    launcher = (ROOT / "tests" / "run_issue10_docker_e2e.ps1").read_text(encoding="utf-8")

    assert "GetTempPath()" in launcher
    assert "$env:OS -eq 'Windows_NT'" in launcher
    assert "$isWindowsHost =" in launcher


def test_issue10_launcher_transfers_only_its_bind_mounts_to_container_user():
    launcher = (ROOT / "tests" / "run_issue10_docker_e2e.ps1").read_text(encoding="utf-8")

    assert "& sudo chown -R '10001:10001' -- $evidenceRoot $controlRoot $custodyRoot" in launcher
    assert "& sudo chown -R $runnerOwner -- $evidenceRoot $controlRoot $custodyRoot" in launcher
    assert launcher.index("chown -R $runnerOwner") > launcher.index("down --remove-orphans --volumes")


def test_issue10_launcher_keeps_host_compose_logs_outside_container_bind_mounts():
    launcher = (ROOT / "tests" / "run_issue10_docker_e2e.ps1").read_text(encoding="utf-8")

    assert "$composeLogRoot = Join-Path $jobRoot 'host-logs'" in launcher
    assert "New-Item -ItemType Directory -Path $evidenceRoot, $controlRoot, $custodyRoot, $buildRoot, $composeLogRoot" in launcher
    assert "Join-Path $composeLogRoot 'compose-capture.log'" in launcher
    assert "Join-Path $composeLogRoot 'compose-verify.log'" in launcher


def test_issue10_launcher_streams_compose_output_before_command_exit(tmp_path):
    powershell = shutil.which("pwsh") or shutil.which("powershell") or shutil.which("powershell.exe")
    if not powershell:
        pytest.skip("PowerShell is required to exercise the Docker launcher")

    bootstrap = tmp_path / "exercise-launcher.ps1"
    bootstrap.write_text(
        """function id {
    if ($args[0] -eq '-u') { Write-Output '1000' } else { Write-Output '1000' }
    $global:LASTEXITCODE = 0
}
function sudo { $global:LASTEXITCODE = 0 }
function docker {
    $global:LASTEXITCODE = 0
    if ($args -contains 'run') {
        $phase = [string]$args[-1]
        if ($phase -eq 'capture') {
            [System.IO.File]::WriteAllText($env:ISSUE10_TEST_MARKER, 'started')
        }
        Write-Output ('[buildkit] phase=' + $phase)
        Start-Sleep -Milliseconds 2000
        Write-Output ('{"phase":"' + $phase + '","status":"passed"}')
    }
}
$env:OS = 'Linux'
& $env:ISSUE10_TEST_RUNNER -DataRoot $env:ISSUE10_TEST_DATA
""",
        encoding="utf-8",
    )
    child_env = os.environ.copy()
    child_env.update(
        {
            "OS": "Linux",
            "ISSUE10_TEST_RUNNER": str(ROOT / "tests" / "run_issue10_docker_e2e.ps1"),
            "ISSUE10_TEST_DATA": str(tmp_path / "data"),
            "ISSUE10_TEST_MARKER": str(tmp_path / "docker-started"),
        }
    )
    process = subprocess.Popen(
        [powershell, "-NoLogo", "-NoProfile", "-File", str(bootstrap)],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        bufsize=1,
        env=child_env,
    )
    observed = queue.Queue()
    lines = []

    def read_output():
        for line in process.stdout:
            line = line.rstrip()
            if line:
                lines.append(line)
                if line.startswith("[buildkit] phase=capture"):
                    observed.put(line)

    reader = threading.Thread(target=read_output, daemon=True)
    reader.start()
    try:
        marker_path = tmp_path / "docker-started"
        marker_deadline = time.monotonic() + 10
        while not marker_path.exists() and process.poll() is None and time.monotonic() < marker_deadline:
            time.sleep(0.05)
        assert marker_path.exists(), "The launcher did not invoke the fake Compose command."
        first_build_line = observed.get(timeout=0.75)
        assert first_build_line == "[buildkit] phase=capture"
        exit_code = process.wait(timeout=20)
    except (queue.Empty, subprocess.TimeoutExpired):
        process.kill()
        process.wait(timeout=5)
        pytest.fail("The launcher did not stream the fake BuildKit line before the command exited.")
    finally:
        reader.join(timeout=5)

    output = "\n".join(lines)
    assert exit_code == 0, output
    assert "[buildkit] phase=verify" in output
    capture_logs = list((tmp_path / "data").glob("run-*/host-logs/compose-capture.log"))
    verify_logs = list((tmp_path / "data").glob("run-*/host-logs/compose-verify.log"))
    assert len(capture_logs) == len(verify_logs) == 1
    assert "[buildkit] phase=capture" in capture_logs[0].read_text(encoding="utf-8")
    assert "[buildkit] phase=verify" in verify_logs[0].read_text(encoding="utf-8")


def test_issue10_docker_e2e_runs_on_a_bounded_hosted_ubuntu_job():
    workflow = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")

    assert "  issue10-docker-e2e:" in workflow
    assert "runs-on: ubuntu-latest" in workflow
    assert "timeout-minutes: 20" in workflow
    assert './tests/run_issue10_docker_e2e.ps1 -DataRoot "$env:RUNNER_TEMP/lvault-issue10"' in workflow


def test_issue10_docker_e2e_branch_gate_requires_same_repo():
    workflow = yaml.safe_load(
        (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    )

    assert workflow["jobs"]["issue10-docker-e2e"]["if"] == (
        "github.event_name == 'push' || "
        "github.event.pull_request.head.ref == 'codex/issue10-docker-e2e-20261206' || "
        "(github.event.pull_request.head.repo.full_name == github.repository && "
        "github.event.pull_request.head.ref == 'codex/issue10-docker-followup-20261207')"
    )


def test_issue10_daily_backup_failure_report_keeps_only_sanitized_errors(tmp_path):
    spec = importlib.util.spec_from_file_location("issue10_docker_e2e", RUNNER_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    module.VAULT = tmp_path
    reports = tmp_path / "reports"
    reports.mkdir()
    (reports / "run_localvault_daily_backup.json").write_text(
        '{"errors":[{"item_path":"/data/vault/private.zip",'
        '"error":"RuntimeError: failed at /data/vault/private.zip for owner@example.invalid token=abc123"}]}'
    )

    assert module.daily_backup_report_errors() == [
        "RuntimeError: failed at <path> for <email> token=<redacted>"
    ]


def test_issue10_docker_e2e_checks_legacy_replica_sealing_and_verified_freshness():
    runner = RUNNER_PATH.read_text(encoding="utf-8")

    assert "create_legacy_replica_manifest" in runner
    assert '"replica-freshness-before-verification"' in runner
    assert '"replica-freshness-after-verification"' in runner
    assert '"daily-backup-with-legacy-replica"' in runner
    assert '"manifest_evidence"' in runner


def test_issue10_docker_e2e_checks_incomplete_daily_backup_is_not_sealed():
    runner = RUNNER_PATH.read_text(encoding="utf-8")

    assert '"incomplete-daily-backup"' in runner
    assert "backup_manifest_count" in runner
    assert "daily backup incomplete operation created a manifest" in runner


def test_issue10_health_evidence_keeps_only_replica_verification_identity():
    spec = importlib.util.spec_from_file_location("issue10_docker_e2e", RUNNER_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)

    result = module.sanitized_cli_result(0, {
        "metrics": {
            "recovery_freshness": {
                "sources": {
                    "replica": {
                        "status": "current",
                        "reason": "verified_replica_manifest",
                        "evidence": {
                            "manifest_sha256": "a" * 64,
                            "manifest_verification": {
                                "status": "verified",
                                "manifest_sha256": "a" * 64,
                                "destination": "C:\\private\\replica",
                            },
                            "manifest": {"path": "C:\\private\\replica\\manifest.json"},
                        },
                    }
                }
            }
        }
    })

    assert result["replica_freshness"] == {
        "status": "current",
        "reason": "verified_replica_manifest",
        "manifest_sha256": "a" * 64,
        "verification_status": "verified",
        "verified_manifest_sha256": "a" * 64,
    }
    assert "private" not in repr(result)
