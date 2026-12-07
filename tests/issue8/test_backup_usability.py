from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import sys

import pytest


HERE = Path(__file__).parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(ROOT / "src"))
sys.path.insert(0, str(HERE))

from run_e2e import _assert_private_fixture_mode, _verify_fixture_backups


def _write_fixture(root: Path) -> tuple[dict[str, object], bytes]:
    documents = [
        {"source_ref": "file:1", "filename": "one.md", "text": "Synthetic archive fixture one."},
        {"source_ref": "file:2", "filename": "two.md", "text": "Synthetic archive fixture two."},
    ]
    records = []
    for document in documents:
        file_id = int(str(document["source_ref"]).split(":", 1)[1])
        content = str(document["text"]).encode("utf-8")
        backup_path = root / f"{file_id:02d}.bin"
        backup_path.write_bytes(content)
        if os.name == "posix":
            backup_path.chmod(0o600)
        records.append({
            "source_ref": document["source_ref"],
            "filename": document["filename"],
            "sha256": hashlib.sha256(content).hexdigest(),
            "size": len(content),
        })
    manifest = json.dumps({
        "schema": 1,
        "provenance": "synthetic test fixture",
        "records": records,
    }, sort_keys=True, separators=(",", ":")).encode("utf-8")
    manifest_path = root / "backup-metadata.json"
    manifest_path.write_bytes(manifest)
    if os.name == "posix":
        manifest_path.chmod(0o600)
    return {"documents": documents, "provenance": "synthetic test fixture"}, manifest


def test_backup_fixture_is_readable_and_matches_its_manifest(tmp_path: Path):
    corpus, manifest = _write_fixture(tmp_path)

    result = _verify_fixture_backups(tmp_path, corpus)

    assert result["files"] == 2
    assert result["sha256_by_file"] == {
        "01.bin": hashlib.sha256((tmp_path / "01.bin").read_bytes()).hexdigest(),
        "02.bin": hashlib.sha256((tmp_path / "02.bin").read_bytes()).hexdigest(),
    }
    assert result["metadata_sha256"] == hashlib.sha256(manifest).hexdigest()


def test_backup_fixture_rejects_unusable_bytes(tmp_path: Path):
    corpus, _ = _write_fixture(tmp_path)
    (tmp_path / "02.bin").write_bytes(b"modified")

    with pytest.raises(RuntimeError, match="backup fixture does not match its manifest"):
        _verify_fixture_backups(tmp_path, corpus)


def test_backup_fixture_rejects_group_or_world_readable_files(tmp_path: Path):
    if os.name != "posix":
        pytest.skip("POSIX file permission modes are exercised by the Docker E2E")
    corpus, _ = _write_fixture(tmp_path)
    (tmp_path / "02.bin").chmod(0o644)

    with pytest.raises(RuntimeError, match="backup fixture permissions are too broad"):
        _verify_fixture_backups(tmp_path, corpus)


def test_fixture_mode_guard_rejects_group_or_other_access():
    _assert_private_fixture_mode(0o600)

    for mode in (0o640, 0o604, 0o644):
        with pytest.raises(RuntimeError, match="backup fixture permissions are too broad"):
            _assert_private_fixture_mode(mode)
