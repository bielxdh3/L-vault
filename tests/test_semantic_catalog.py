from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess

import pytest

from localvault import db
from localvault import semantic_catalog
from localvault.config import default_config
from localvault.semantic_archive import SemanticArchive

try:
    from localvault.semantic_catalog import rebuild_catalog_index, search_semantic_indexes
except ImportError:
    rebuild_catalog_index = None
    search_semantic_indexes = None


def _make_private_directory(path: Path) -> None:
    if os.name == "nt":
        from localvault.semantic_archive import _query_windows_acl_facts

        facts, = _query_windows_acl_facts([path])
        caller_sid = str(facts.get("caller_sid", ""))
        owner_sid = str(facts.get("expected_owner_sid", ""))
        icacls = Path(os.environ["SystemRoot"]) / "System32" / "icacls.exe"
        inherit = "(OI)(CI)"
        grants = [f"*{caller_sid}:{inherit}F", f"*S-1-5-18:{inherit}F", f"*S-1-5-32-544:{inherit}F"]
        for arguments in (
            ["/reset"],
            ["/setowner", f"*{owner_sid}"],
            ["/inheritance:r", "/grant:r", *grants],
        ):
            result = subprocess.run([str(icacls), str(path), *arguments], capture_output=True, text=True, check=False)
            if result.returncode:
                raise RuntimeError("could not prepare disposable private directory")
    else:
        path.chmod(0o700)


@pytest.fixture(autouse=True)
def _private_temp_path(tmp_path: Path):
    _make_private_directory(tmp_path)


def _catalog_root(root: Path) -> tuple[Path, Path]:
    vault = root / "vault"
    vault.mkdir()
    index_dir = root / "index" / "semantic"
    index_dir.mkdir(parents=True)
    _make_private_directory(index_dir)
    db.init_db(root / "db" / "localvault.sqlite")
    options = default_config(root)["semantic_archive"]
    options.update({"text_index_enabled": True, "index_dir": str(index_dir)})
    return vault, index_dir


def _fake_adapter(monkeypatch, vector_for_text):
    captured = []

    class FakeProcess:
        returncode = 0

        def __init__(self, stdout):
            self.stdout = stdout

        def communicate(self, input, timeout):
            payload = json.loads(input)
            captured.append((payload["text"], timeout))
            vector = vector_for_text(payload["text"])
            self.stdout.write(json.dumps({"schema": 1, "embedding": vector}).encode("utf-8"))

        def poll(self):
            return self.returncode

        def kill(self):
            self.returncode = -9

    monkeypatch.setattr(
        subprocess,
        "Popen",
        lambda arguments, **kwargs: FakeProcess(kwargs["stdout"]),
    )
    return captured


def test_catalog_indexes_email_and_supported_text_with_source_provenance(tmp_path: Path):
    assert rebuild_catalog_index is not None, "catalog semantic index is not implemented"
    vault, index_dir = _catalog_root(tmp_path)
    doc = vault / "documents" / "garden.md"
    doc.parent.mkdir()
    doc_bytes = b"Garden soil helps tomatoes and herbs grow."
    doc.write_bytes(doc_bytes)
    doc_hash = hashlib.sha256(doc_bytes).hexdigest()
    with db.connect(tmp_path / "db" / "localvault.sqlite") as conn:
        conn.execute(
            "INSERT INTO files (sha256,path,media_type,mime_type,size) VALUES (?,?,?,?,?)",
            (doc_hash, str(doc), "document", "text/markdown", len(doc_bytes)),
        )
        conn.execute(
            "INSERT INTO gmail_messages (gmail_id,subject,sender,raw_sha256,source) VALUES (?,?,?,?,?)",
            ("msg-1", "Space garden notes", "local@example.test", "synthetic-email-hash", "fixture"),
        )
        message_id = conn.execute("SELECT id FROM gmail_messages WHERE gmail_id='msg-1'").fetchone()[0]
        conn.execute(
            "INSERT INTO gmail_bodies (gmail_message_id,body_text) VALUES (?,?)",
            (message_id, "The greenhouse experiment used low gravity for tomato seedlings."),
        )
    before = doc.read_bytes()

    report = rebuild_catalog_index(tmp_path, options=default_config(tmp_path)["semantic_archive"] | {
        "text_index_enabled": True,
        "index_dir": str(index_dir),
    })

    assert report.published is True
    archive = SemanticArchive(index_dir / "text.sqlite")
    garden, = archive.search("tomatoes")
    email, = archive.search("greenhouse")
    assert garden.source_ref == "file:1"
    assert garden.metadata["source_sha256"] == doc_hash
    assert garden.metadata["filename"] == "garden.md"
    assert email.source_ref == "gmail:msg-1"
    assert email.metadata["source_sha256"] == "synthetic-email-hash"
    assert doc.read_bytes() == before


def test_local_vectors_find_related_catalog_text_and_report_search_signals(tmp_path: Path, monkeypatch):
    assert rebuild_catalog_index is not None and search_semantic_indexes is not None, "semantic catalog search is not implemented"
    vault, index_dir = _catalog_root(tmp_path)
    sources = (
        ("feline.txt", "A domestic feline is resting near the window."),
        ("sailboat.txt", "A sailboat crosses a quiet ocean."),
    )
    with db.connect(tmp_path / "db" / "localvault.sqlite") as conn:
        for filename, text in sources:
            path = vault / filename
            content = text.encode("utf-8")
            path.write_bytes(content)
            conn.execute(
                "INSERT INTO files (sha256,path,media_type,mime_type,size) VALUES (?,?,?,?,?)",
                (hashlib.sha256(content).hexdigest(), str(path), "document", "text/plain", len(content)),
            )
    executable = tmp_path / "fake-embedder.exe"
    model = tmp_path / "fake-model.bin"
    executable.write_bytes(b"synthetic adapter")
    model.write_bytes(b"synthetic model")
    options = default_config(tmp_path)["semantic_archive"] | {
        "text_index_enabled": True,
        "semantic_enabled": True,
        "embedding_executable": str(executable),
        "embedding_model": str(model),
        "index_dir": str(index_dir),
    }
    calls = _fake_adapter(
        monkeypatch,
        lambda text: [0.99, 0.01] if "cat" in text.casefold() else (
            [0.0, 1.0] if "sailboat" in text.casefold() else [1.0, 0.0]
        ),
    )

    indexed = rebuild_catalog_index(tmp_path, options=options)
    found = search_semantic_indexes(tmp_path, "cat", options=options, top_k=3)

    assert indexed.published is True
    assert found.index_status == "ready"
    assert found.embedding_status == "embedded"
    assert found.results[0].source_ref == "file:1"
    assert found.results[0].lexical_score is None
    assert found.results[0].vector_score > 0.99
    assert found.results[0].evidence == "vector"
    assert found.results[0].metadata["embedding_model_sha256"]
    assert [text for text, _ in calls] == [
        "A domestic feline is resting near the window.",
        "A sailboat crosses a quiet ocean.",
        "cat",
    ]


def test_search_reports_when_the_index_is_disabled_or_not_yet_prepared(tmp_path: Path):
    assert search_semantic_indexes is not None, "semantic catalog search is not implemented"
    disabled = default_config(tmp_path)["semantic_archive"]
    missing = disabled | {"text_index_enabled": True}

    disabled_report = search_semantic_indexes(tmp_path, "gato", options=disabled)
    missing_report = search_semantic_indexes(tmp_path, "gato", options=missing)

    assert disabled_report.results == ()
    assert disabled_report.index_status == "disabled"
    assert missing_report.results == ()
    assert missing_report.index_status == "missing"


def test_search_reports_an_unreadable_index_instead_of_no_results(tmp_path: Path):
    assert search_semantic_indexes is not None, "semantic catalog search is not implemented"
    index_dir = tmp_path / "index" / "semantic"
    index_dir.mkdir(parents=True)
    _make_private_directory(index_dir)
    (index_dir / "text.sqlite").write_bytes(b"not a sqlite index")
    options = default_config(tmp_path)["semantic_archive"] | {"text_index_enabled": True}

    report = search_semantic_indexes(tmp_path, "gato", options=options)

    assert report.results == ()
    assert report.index_status == "unavailable"
    assert "semantic_index_unavailable" in report.warnings


def test_rebuild_recovers_from_a_corrupt_catalog_index(tmp_path: Path):
    assert rebuild_catalog_index is not None and search_semantic_indexes is not None, "semantic catalog search is not implemented"
    vault, index_dir = _catalog_root(tmp_path)
    path = vault / "recovered.txt"
    content = b"Recovered orchard note."
    path.write_bytes(content)
    with db.connect(tmp_path / "db" / "localvault.sqlite") as conn:
        conn.execute(
            "INSERT INTO files (sha256,path,media_type,mime_type,size) VALUES (?,?,?,?,?)",
            (hashlib.sha256(content).hexdigest(), str(path), "document", "text/plain", len(content)),
        )
    (index_dir / "text.sqlite").write_bytes(b"not a sqlite index")
    options = default_config(tmp_path)["semantic_archive"] | {
        "text_index_enabled": True,
        "index_dir": str(index_dir),
    }

    report = rebuild_catalog_index(tmp_path, options=options)
    found = search_semantic_indexes(tmp_path, "orchard", options=options)

    assert report.published is True
    assert report.indexed_count == 1
    assert found.index_status == "ready"
    assert found.results[0].source_ref == "file:1"


def test_rebuild_recovers_from_damaged_catalog_index_pages(tmp_path: Path):
    assert rebuild_catalog_index is not None and search_semantic_indexes is not None, "semantic catalog search is not implemented"
    from localvault.semantic_archive import ArchiveChunk

    vault, index_dir = _catalog_root(tmp_path)
    index_path = index_dir / "text.sqlite"
    archive = SemanticArchive(index_path)
    archive.rebuild(
        ArchiveChunk(f"file:seed-{index}", "chunk", "synthetic damaged page text " * 20)
        for index in range(2000)
    )
    payload = bytearray(index_path.read_bytes())
    assert len(payload) > 16_384
    payload[-8192:] = b"\x00" * 8192
    index_path.write_bytes(payload)
    path = vault / "recovered.txt"
    content = b"Recovered orchard note."
    path.write_bytes(content)
    with db.connect(tmp_path / "db" / "localvault.sqlite") as conn:
        conn.execute(
            "INSERT INTO files (sha256,path,media_type,mime_type,size) VALUES (?,?,?,?,?)",
            (hashlib.sha256(content).hexdigest(), str(path), "document", "text/plain", len(content)),
        )
    options = default_config(tmp_path)["semantic_archive"] | {
        "text_index_enabled": True,
        "index_dir": str(index_dir),
    }

    broken = search_semantic_indexes(tmp_path, "orchard", options=options)
    report = rebuild_catalog_index(tmp_path, options=options)
    found = search_semantic_indexes(tmp_path, "orchard", options=options)

    assert broken.index_status == "unavailable"
    assert report.published is True
    assert report.indexed_count == 1
    assert found.index_status == "ready"
    assert found.results[0].source_ref == "file:1"


def test_catalog_damage_keeps_a_healthy_search_index(tmp_path: Path):
    assert rebuild_catalog_index is not None and search_semantic_indexes is not None, "semantic catalog search is not implemented"
    vault, index_dir = _catalog_root(tmp_path)
    path = vault / "preserved.txt"
    content = b"Preserved orchard note."
    path.write_bytes(content)
    catalog = tmp_path / "db" / "localvault.sqlite"
    with db.connect(catalog) as conn:
        conn.execute(
            "INSERT INTO files (sha256,path,media_type,mime_type,size) VALUES (?,?,?,?,?)",
            (hashlib.sha256(content).hexdigest(), str(path), "document", "text/plain", len(content)),
        )
    options = default_config(tmp_path)["semantic_archive"] | {
        "text_index_enabled": True,
        "index_dir": str(index_dir),
    }
    initial = rebuild_catalog_index(tmp_path, options=options)
    assert initial.published is True
    with db.connect(catalog) as conn:
        conn.executemany(
            "INSERT INTO files (sha256,path,media_type,mime_type,size) VALUES (?,?,?,?,?)",
            [
                (
                    hashlib.sha256(f"skip-{index}".encode()).hexdigest(),
                    f"C:/synthetic/skip-{index}.eml",
                    "document",
                    "message/rfc822",
                    0,
                )
                for index in range(2000)
            ],
        )
    payload = bytearray(catalog.read_bytes())
    assert len(payload) > 16_384
    payload[-8192:] = b"\x00" * 8192
    catalog.write_bytes(payload)

    report = rebuild_catalog_index(tmp_path, options=options)
    found = search_semantic_indexes(tmp_path, "orchard", options=options)

    assert report.published is False
    assert report.indexed_count == 0
    assert report.results == (
        semantic_catalog.CatalogProcessingResult("catalog", "unavailable", "source_catalog_unreadable"),
    )
    assert found.index_status == "ready"
    assert found.results[0].source_ref == "file:1"


def test_rebuild_recovers_from_an_incompatible_catalog_schema(tmp_path: Path):
    assert rebuild_catalog_index is not None and search_semantic_indexes is not None, "semantic catalog search is not implemented"
    _, index_dir = _catalog_root(tmp_path)
    index_path = index_dir / "text.sqlite"
    connection = sqlite3.connect(index_path)
    try:
        connection.execute("PRAGMA application_id = 1")
        connection.commit()
    finally:
        connection.close()
    options = default_config(tmp_path)["semantic_archive"] | {
        "text_index_enabled": True,
        "index_dir": str(index_dir),
    }

    report = rebuild_catalog_index(tmp_path, options=options)
    found = search_semantic_indexes(tmp_path, "gato", options=options)

    assert report.published is True
    assert found.index_status == "ready"


def test_search_uses_lexical_fallback_when_local_adapter_changes(tmp_path: Path, monkeypatch):
    assert rebuild_catalog_index is not None and search_semantic_indexes is not None, "semantic catalog search is not implemented"
    vault, index_dir = _catalog_root(tmp_path)
    path = vault / "cat.txt"
    content = b"A domestic feline is resting near the window."
    path.write_bytes(content)
    with db.connect(tmp_path / "db" / "localvault.sqlite") as conn:
        conn.execute(
            "INSERT INTO files (sha256,path,media_type,mime_type,size) VALUES (?,?,?,?,?)",
            (hashlib.sha256(content).hexdigest(), str(path), "document", "text/plain", len(content)),
        )
    executable = tmp_path / "fake-embedder.exe"
    model = tmp_path / "fake-model.bin"
    executable.write_bytes(b"synthetic adapter version one")
    model.write_bytes(b"synthetic model")
    options = default_config(tmp_path)["semantic_archive"] | {
        "text_index_enabled": True,
        "semantic_enabled": True,
        "embedding_executable": str(executable),
        "embedding_model": str(model),
        "index_dir": str(index_dir),
    }
    _fake_adapter(monkeypatch, lambda text: [1.0, 0.0] if "feline" in text.casefold() else [0.0, 1.0])

    indexed = rebuild_catalog_index(tmp_path, options=options)
    initial = search_semantic_indexes(tmp_path, "feline", options=options)
    executable.write_bytes(b"synthetic adapter version two")
    after_adapter_change = search_semantic_indexes(tmp_path, "feline", options=options)

    assert indexed.published is True
    assert initial.results[0].evidence == "hybrid"
    assert after_adapter_change.embedding_status == "embedded"
    assert after_adapter_change.results[0].source_ref == "file:1"
    assert after_adapter_change.results[0].vector_score is None
    assert after_adapter_change.results[0].evidence == "lexical"


def test_embedding_failure_keeps_complete_index_and_search_falls_back_to_lexical(tmp_path: Path):
    assert rebuild_catalog_index is not None and search_semantic_indexes is not None, "semantic catalog search is not implemented"
    vault, index_dir = _catalog_root(tmp_path)
    path = vault / "field-notes.txt"
    content = b"Orchard berries ripen after the spring rain."
    path.write_bytes(content)
    digest = hashlib.sha256(content).hexdigest()
    with db.connect(tmp_path / "db" / "localvault.sqlite") as conn:
        conn.execute(
            "INSERT INTO files (sha256,path,media_type,mime_type,size) VALUES (?,?,?,?,?)",
            (digest, str(path), "document", "text/plain", len(content)),
        )
    options = default_config(tmp_path)["semantic_archive"] | {
        "text_index_enabled": True,
        "index_dir": str(index_dir),
    }
    initial = rebuild_catalog_index(tmp_path, options=options)
    assert initial.published is True

    failing = options | {
        "semantic_enabled": True,
        "embedding_executable": str(tmp_path / "missing.exe"),
        "embedding_model": str(tmp_path / "missing-model.bin"),
    }
    failed = rebuild_catalog_index(tmp_path, options=failing)
    found = search_semantic_indexes(tmp_path, "orchard", options=failing)

    assert failed.published is False
    assert SemanticArchive(index_dir / "text.sqlite").search("berries")[0].source_ref == "file:1"
    assert found.embedding_status == "unavailable"
    assert found.results[0].source_ref == "file:1"
    assert found.results[0].evidence == "lexical"


def test_stale_catalog_source_stops_rebuild_before_embedding_and_preserves_index(tmp_path: Path, monkeypatch):
    assert rebuild_catalog_index is not None, "catalog semantic index is not implemented"
    vault, index_dir = _catalog_root(tmp_path)
    stale = vault / "stale.txt"
    later = vault / "later.txt"
    stale.write_text("Original marmalade recipe.", encoding="utf-8")
    later.write_text("A fresh synthetic lighthouse note.", encoding="utf-8")
    with db.connect(tmp_path / "db" / "localvault.sqlite") as conn:
        for path in (stale, later):
            content = path.read_bytes()
            conn.execute(
                "INSERT INTO files (sha256,path,media_type,mime_type,size) VALUES (?,?,?,?,?)",
                (hashlib.sha256(content).hexdigest(), str(path), "document", "text/plain", len(content)),
            )
    options = default_config(tmp_path)["semantic_archive"] | {
        "text_index_enabled": True,
        "index_dir": str(index_dir),
    }
    initial = rebuild_catalog_index(tmp_path, options=options)
    assert initial.published is True
    stale.write_text("Changed source without catalog refresh.", encoding="utf-8")

    executable = tmp_path / "fake-embedder.exe"
    model = tmp_path / "fake-model.bin"
    executable.write_bytes(b"synthetic adapter")
    model.write_bytes(b"synthetic model")
    options.update({
        "semantic_enabled": True,
        "embedding_executable": str(executable),
        "embedding_model": str(model),
    })
    calls = _fake_adapter(monkeypatch, lambda _text: [1.0, 0.0])

    failed = rebuild_catalog_index(tmp_path, options=options)
    archive = SemanticArchive(index_dir / "text.sqlite")

    assert failed.published is False
    assert any(item.status == "stale_source" and item.source_ref == "file:1" for item in failed.results)
    assert calls == []
    assert archive.search("marmalade")[0].source_ref == "file:1"
    assert archive.search("lighthouse")[0].source_ref == "file:2"


def test_oversized_gmail_body_prevents_partial_catalog_publication(tmp_path: Path, monkeypatch):
    assert rebuild_catalog_index is not None, "catalog semantic index is not implemented"
    _catalog_root(tmp_path)
    monkeypatch.setattr(semantic_catalog, "_MAX_GMAIL_TEXT_CHARS", 16, raising=False)
    with db.connect(tmp_path / "db" / "localvault.sqlite") as conn:
        for gmail_id, body in (("small", "a short body"), ("large", "x" * 17)):
            conn.execute(
                "INSERT INTO gmail_messages (gmail_id,subject,sender,source) VALUES (?,?,?,?)",
                (gmail_id, "Synthetic subject", "local@example.test", "fixture"),
            )
            message_id = conn.execute("SELECT id FROM gmail_messages WHERE gmail_id=?", (gmail_id,)).fetchone()[0]
            conn.execute(
                "INSERT INTO gmail_bodies (gmail_message_id,body_text) VALUES (?,?)",
                (message_id, body),
            )
    options = default_config(tmp_path)["semantic_archive"] | {
        "text_index_enabled": True,
        "index_dir": str(tmp_path / "index" / "semantic"),
    }

    report = rebuild_catalog_index(tmp_path, options=options)

    assert report.published is False
    assert report.indexed_count == 1
    assert any(item.status == "failed" and item.reason == "text_source_too_large" for item in report.results)


def test_unsupported_catalog_document_is_reported_without_indexing(tmp_path: Path):
    assert rebuild_catalog_index is not None, "catalog semantic index is not implemented"
    vault, index_dir = _catalog_root(tmp_path)
    path = vault / "private-scan.pdf"
    content = b"synthetic unsupported document"
    path.write_bytes(content)
    with db.connect(tmp_path / "db" / "localvault.sqlite") as conn:
        conn.execute(
            "INSERT INTO files (sha256,path,media_type,mime_type,size) VALUES (?,?,?,?,?)",
            (hashlib.sha256(content).hexdigest(), str(path), "document", "application/pdf", len(content)),
        )
    options = default_config(tmp_path)["semantic_archive"] | {
        "text_index_enabled": True,
        "index_dir": str(index_dir),
    }

    report = rebuild_catalog_index(tmp_path, options=options)

    assert report.published is True
    assert report.indexed_count == 0
    assert report.results == (semantic_catalog.CatalogProcessingResult("file:1", "unsupported", "unsupported_text_type"),)
    assert SemanticArchive(index_dir / "text.sqlite").search("unsupported") == []


def test_catalog_source_outside_vault_is_rejected(tmp_path: Path):
    assert rebuild_catalog_index is not None, "catalog semantic index is not implemented"
    _catalog_root(tmp_path)
    external = tmp_path / "outside.txt"
    content = b"synthetic external source"
    external.write_bytes(content)
    with db.connect(tmp_path / "db" / "localvault.sqlite") as conn:
        conn.execute(
            "INSERT INTO files (sha256,path,media_type,mime_type,size) VALUES (?,?,?,?,?)",
            (hashlib.sha256(content).hexdigest(), str(external), "document", "text/plain", len(content)),
        )
    options = default_config(tmp_path)["semantic_archive"] | {
        "text_index_enabled": True,
        "index_dir": str(tmp_path / "index" / "semantic"),
    }

    report = rebuild_catalog_index(tmp_path, options=options)

    assert report.published is False
    assert report.results == (semantic_catalog.CatalogProcessingResult("file:1", "unavailable", "source_outside_vault"),)
