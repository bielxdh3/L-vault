from pathlib import Path


DRIVER = Path(__file__).with_name("driver.py")
RUNNER = Path(__file__).with_name("run.ps1")


def test_restore_summary_reports_unlinked_backup_manifest():
    source = DRIVER.read_text(encoding="utf-8")

    assert '"backup_manifest": drill["evidence"]["backup_manifest"]["status"]' in source


def test_docker_runner_streams_plain_build_progress():
    source = RUNNER.read_text(encoding="utf-8")

    assert 'docker compose --progress plain --project-name $project --file compose.yaml build' in source
    assert 'Write-Host $line' in source
