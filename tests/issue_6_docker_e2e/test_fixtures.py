from __future__ import annotations

import hashlib
import json
import subprocess
import sys
from pathlib import Path
from zipfile import ZipFile


FIXTURE_HELPER = Path(__file__).with_name("fixture_data.py")


def _run_helper(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(FIXTURE_HELPER), *args],
        capture_output=True,
        text=True,
        check=False,
    )


def test_generated_takeout_is_deterministic_and_contains_supported_objects(tmp_path: Path):
    archives = []
    for name in ("first", "second"):
        completed = _run_helper("--create", str(tmp_path / name))
        assert completed.returncode == 0, completed.stderr
        result = json.loads(completed.stdout)
        archives.append(tmp_path / name / "source" / result["archive"])

    assert archives[0].read_bytes() == archives[1].read_bytes()
    with ZipFile(archives[0]) as archive:
        names = archive.namelist()
        assert "Takeout/Mail/mail.mbox" in names
        assert "Takeout/Google Photos/Album-Blue/Nested/shared-image.png" in names
        assert "Takeout/Google Photos/Album-Red/shared-image.png" in names
        assert "Takeout/Google Photos/Album-Blue/Nested/shared-image.png.json" in names
        assert archive.read("Takeout/Mail/mail.mbox").count(b"Message-ID:") == 2
        assert b"SYNTHETIC FIXTURE" in archive.read("Takeout/Mail/mail.mbox")


def test_source_fingerprint_detects_content_changes(tmp_path: Path):
    created = _run_helper("--create", str(tmp_path))
    assert created.returncode == 0, created.stderr
    archive = tmp_path / "source" / json.loads(created.stdout)["archive"]

    before = _run_helper("--fingerprint", str(archive.parent))
    assert before.returncode == 0, before.stderr
    original = json.loads(before.stdout)
    archive.write_bytes(archive.read_bytes() + b"changed")

    after = _run_helper("--fingerprint", str(archive.parent))
    assert after.returncode == 0, after.stderr
    changed = json.loads(after.stdout)
    assert changed != original
    assert changed[archive.name]["sha256"] == hashlib.sha256(archive.read_bytes()).hexdigest()
