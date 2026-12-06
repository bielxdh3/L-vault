from __future__ import annotations

import hashlib
import json
from pathlib import Path
import sys

import pytest


HERE = Path(__file__).parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(ROOT / "src"))
sys.path.insert(0, str(HERE))

from run_e2e import _verify_fixture_backups


def _write_fixture(root: Path) -> tuple[dict[str, object], bytes]:
    documents = [
        {"source_ref": "file:1", "filename": "one.md", "text": "Synthetic archive fixture one."},
        {"source_ref": "file:2", "filename": "two.md", "text": "Synthetic archive fixture two."},
    ]
    records = []
    for document in documents:
        file_id = int(str(document["source_ref"]).split(":", 1)[1])
        content = str(document["text"]).encode("utf-8")
        (root / f"{file_id:02d}.bin").write_bytes(content)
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
    (root / "backup-metadata.json").write_bytes(manifest)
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
