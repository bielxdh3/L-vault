import os
import sqlite3
import stat
import subprocess
from pathlib import Path

import pytest

from localvault.semantic_archive import ArchiveChunk, SemanticArchive


def _set_windows_acl(path: Path, *, is_directory: bool, expose_to_everyone: bool = False) -> None:
    from localvault.semantic_archive import _query_windows_acl_facts

    facts, = _query_windows_acl_facts([path])
    caller_sid = str(facts.get("caller_sid", ""))
    owner_sid = str(facts.get("expected_owner_sid", ""))
    if not caller_sid or not owner_sid:
        raise RuntimeError("could not identify disposable Windows ACL fixture owner")
    icacls = Path(os.environ["SystemRoot"]) / "System32" / "icacls.exe"
    inherit = "(OI)(CI)" if is_directory else ""
    arguments = [f"*{caller_sid}:{inherit}F", f"*S-1-5-18:{inherit}F", f"*S-1-5-32-544:{inherit}F"]
    result = subprocess.run([str(icacls), str(path), "/reset"], capture_output=True, text=True, check=False)
    if result.returncode:
        raise RuntimeError("could not reset disposable Windows ACL fixture")
    result = subprocess.run([str(icacls), str(path), "/setowner", f"*{owner_sid}"], capture_output=True, text=True, check=False)
    if result.returncode:
        raise RuntimeError("could not set disposable Windows ACL fixture owner")
    result = subprocess.run([str(icacls), str(path), "/inheritance:r", "/grant:r", *arguments], capture_output=True, text=True, check=False)
    if result.returncode:
        raise RuntimeError("could not prepare disposable Windows ACL fixture")
    if expose_to_everyone:
        result = subprocess.run([str(icacls), str(path), "/grant", "*S-1-1-0:R"], capture_output=True, text=True, check=False)
        if result.returncode:
            raise RuntimeError("could not expose disposable Windows ACL fixture")


@pytest.fixture(autouse=True)
def _private_tmp_path(tmp_path):
    if os.name == "nt":
        _set_windows_acl(tmp_path, is_directory=True)
    else:
        tmp_path.chmod(0o700)


def _make_directory_unsafe(path: Path) -> None:
    if os.name == "nt":
        _set_windows_acl(path, is_directory=True, expose_to_everyone=True)
    else:
        path.chmod(0o777)


def _assert_private_path(path: Path, *, is_directory: bool = False) -> None:
    if os.name == "nt":
        from localvault.semantic_archive import _query_windows_acl_facts

        row, = _query_windows_acl_facts([path])
        assert row["exists"] is True
        assert row["reparse"] is False
        assert row["is_directory"] is is_directory
        assert row["owner_sid"] == row["expected_owner_sid"]
        allowed = {row["caller_sid"], row["expected_owner_sid"], "S-1-5-18", "S-1-5-32-544", "S-1-3-0", "S-1-3-4"}
        assert all(not rule["allow"] or rule["sid"] in allowed for rule in row["rules"])
    else:
        info = path.lstat()
        assert stat.S_ISDIR(info.st_mode) if is_directory else stat.S_ISREG(info.st_mode)
        assert info.st_uid == os.geteuid()
        assert stat.S_IMODE(info.st_mode) == (0o700 if is_directory else 0o600)


def test_archive_requires_an_explicit_index_path():
    with pytest.raises(TypeError):
        SemanticArchive()


def test_lexical_search_reports_only_lexical_evidence(tmp_path):
    archive = SemanticArchive(tmp_path / "derived.sqlite")
    archive.upsert(ArchiveChunk("mail:1", "part:1", "A note about garden tomatoes."))

    result, = archive.search("garden tomato")

    assert (result.source_ref, result.chunk_id) == ("mail:1", "part:1")
    assert result.lexical_score == 0.5
    assert result.vector_score is None
    assert result.evidence == "lexical"


def test_vector_search_retrieves_related_text_without_query_terms(tmp_path):
    archive = SemanticArchive(tmp_path / "derived.sqlite")
    archive.upsert(ArchiveChunk("photo:1", "caption:1", "A domestic feline sleeping.", embedding=[1.0, 0.0]))
    archive.upsert(ArchiveChunk("photo:2", "caption:1", "A boat crossing a lake.", embedding=[0.0, 1.0]))

    result, = archive.search("cat", query_embedding=[0.99, 0.01], top_k=1)

    assert result.source_ref == "photo:1"
    assert result.lexical_score is None
    assert result.vector_score == pytest.approx(0.999948988700964)
    assert result.evidence == "vector"


def test_hybrid_search_exposes_lexical_and_vector_scores(tmp_path):
    archive = SemanticArchive(tmp_path / "derived.sqlite")
    archive.upsert(ArchiveChunk("doc:1", "chunk:1", "garden soil", embedding=[1.0, 0.0]))

    result, = archive.search("garden", query_embedding=[1.0, 0.0])

    assert result.lexical_score == 1.0
    assert result.vector_score == pytest.approx(1.0)
    assert result.evidence == "hybrid"


def test_query_embedding_from_another_local_model_uses_lexical_fallback(tmp_path):
    archive = SemanticArchive(tmp_path / "derived.sqlite")
    archive.upsert(ArchiveChunk(
        "doc:1", "chunk:1", "garden soil", {"embedding_model_sha256": "old-model"}, [1.0, 0.0]
    ))

    try:
        result, = archive.search("garden", query_embedding=[0.0, 1.0], embedding_model_sha256="new-model")
    except TypeError:
        result, = archive.search("garden", query_embedding=[0.0, 1.0])

    assert result.lexical_score == 1.0
    assert result.vector_score is None
    assert result.evidence == "lexical"


def test_query_embedding_from_another_local_adapter_uses_lexical_fallback(tmp_path):
    archive = SemanticArchive(tmp_path / "derived.sqlite")
    archive.upsert(ArchiveChunk(
        "doc:1", "chunk:1", "garden soil",
        {"embedding_model_sha256": "same-model", "embedding_executable_sha256": "old-adapter"},
        [1.0, 0.0],
    ))

    result, = archive.search(
        "garden",
        query_embedding=[0.0, 1.0],
        embedding_model_sha256="same-model",
        embedding_executable_sha256="new-adapter",
    )

    assert result.lexical_score == 1.0
    assert result.vector_score is None
    assert result.evidence == "lexical"


def test_missing_vectors_fall_back_to_lexical_evidence(tmp_path):
    archive = SemanticArchive(tmp_path / "derived.sqlite")
    archive.upsert(ArchiveChunk("doc:1", "chunk:1", "garden soil"))

    result, = archive.search("garden", query_embedding=[1.0, 0.0])

    assert result.lexical_score == 1.0
    assert result.vector_score is None
    assert result.evidence == "lexical"


def test_ties_are_stable_and_top_k_is_bounded(tmp_path):
    archive = SemanticArchive(tmp_path / "derived.sqlite")
    for index in range(55):
        archive.upsert(ArchiveChunk(f"doc:{54-index:02}", "chunk:1", "shared phrase"))

    results = archive.search("shared", top_k=3)

    assert [item.source_ref for item in results] == ["doc:00", "doc:01", "doc:02"]
    assert len(archive.search("shared", top_k=50)) == 50
    with pytest.raises(ValueError):
        archive.search("shared", top_k=51)


def test_upsert_and_delete_are_idempotent(tmp_path):
    archive = SemanticArchive(tmp_path / "derived.sqlite")
    chunk = ArchiveChunk("doc:1", "chunk:1", "first text", {"kind": "note"})
    archive.upsert(chunk)
    archive.upsert(ArchiveChunk("doc:1", "chunk:1", "updated text", {"kind": "note"}))

    result, = archive.search("updated")
    assert result.text == "updated text"
    assert result.metadata == {"kind": "note"}
    assert archive.delete("doc:1", "chunk:1") == 1
    assert archive.delete("doc:1", "chunk:1") == 0
    assert archive.search("updated") == []


def test_failed_rebuild_rolls_back_and_reset_only_clears_the_index(tmp_path):
    archive = SemanticArchive(tmp_path / "derived.sqlite")
    archive.upsert(ArchiveChunk("old:1", "chunk:1", "preserved row"))

    with pytest.raises(ValueError, match="dimension"):
        archive.rebuild([
            ArchiveChunk("new:1", "chunk:1", "valid vector", embedding=[1.0, 0.0]),
            ArchiveChunk("new:2", "chunk:1", "wrong dimension", embedding=[1.0]),
        ])
    assert archive.search("preserved")

    source_catalog = tmp_path / "source-catalog.sqlite"
    with sqlite3.connect(source_catalog) as conn:
        conn.execute("CREATE TABLE source_rows (id TEXT PRIMARY KEY, value TEXT)")
        conn.execute("INSERT INTO source_rows VALUES ('one', 'unchanged')")
    original_catalog = source_catalog.read_bytes()

    archive.rebuild([ArchiveChunk("rebuilt:1", "chunk:1", "new derived content")])
    assert [item.source_ref for item in archive.search("derived")] == ["rebuilt:1"]
    archive.reset()
    assert archive.search("derived") == []
    assert source_catalog.read_bytes() == original_catalog
    with sqlite3.connect(source_catalog) as conn:
        assert conn.execute("SELECT value FROM source_rows WHERE id='one'").fetchone() == ("unchanged",)


def _create_v1_archive(index_path: Path, *, source_ref: str, text: str) -> None:
    with sqlite3.connect(index_path) as connection:
        connection.execute("PRAGMA application_id = 0x4C564958")
        connection.execute("PRAGMA user_version = 1")
        connection.execute(
            "CREATE TABLE chunks ("
            "source_ref TEXT NOT NULL, chunk_id TEXT NOT NULL, text TEXT NOT NULL, "
            "metadata TEXT NOT NULL, embedding TEXT, PRIMARY KEY (source_ref, chunk_id))"
        )
        connection.execute("CREATE TABLE archive_state (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
        connection.execute(
            "INSERT INTO chunks (source_ref, chunk_id, text, metadata, embedding) VALUES (?, ?, ?, '{}', NULL)",
            (source_ref, "chunk:1", text),
        )


def test_vectorless_rebuild_avoids_repeated_staging_scans_and_keeps_dimension_state(tmp_path, monkeypatch):
    scan_calls = 0
    clear_unused_dimension = SemanticArchive._clear_unused_dimension

    def count_scans(conn, *, staging=False):
        nonlocal scan_calls
        scan_calls += 1
        clear_unused_dimension(conn, staging=staging)

    monkeypatch.setattr(SemanticArchive, "_clear_unused_dimension", staticmethod(count_scans))
    index_path = tmp_path / "derived.sqlite"
    archive = SemanticArchive(index_path)

    archive.rebuild([
        *[
            ArchiveChunk(f"plain:{number}", "chunk:1", f"content item {number}")
            for number in range(256)
        ],
        ArchiveChunk("vector:1", "chunk:1", "vector evidence", embedding=[1.0, 0.0]),
        *[
            ArchiveChunk(f"plain:tail:{number}", "chunk:1", f"tail item {number}")
            for number in range(256)
        ],
    ])

    assert scan_calls == 0
    with sqlite3.connect(index_path) as connection:
        assert connection.execute("SELECT COUNT(*) FROM chunks").fetchone() == (513,)
        assert connection.execute("SELECT value FROM archive_state WHERE key='vector_dimension'").fetchone() == ("2",)
    result, = archive.search("unmatched words", query_embedding=[1.0, 0.0])
    assert result.vector_score == pytest.approx(1.0)
    assert result.evidence == "vector"

    archive.upsert(ArchiveChunk("vector:1", "chunk:1", "lexical evidence"))

    assert scan_calls == 1
    with sqlite3.connect(index_path) as connection:
        assert connection.execute("SELECT value FROM archive_state WHERE key='vector_dimension'").fetchone() is None
    result, = archive.search("lexical", query_embedding=[1.0, 0.0])
    assert result.vector_score is None
    assert result.evidence == "lexical"


def test_v1_archive_resumes_staged_rebuild_after_interruption(tmp_path, monkeypatch):
    from localvault import semantic_archive

    monkeypatch.setattr(semantic_archive, "_REBUILD_BATCH_SIZE", 2, raising=False)
    index_path = tmp_path / "derived.sqlite"
    _create_v1_archive(index_path, source_ref="old:1", text="preserved complete index")
    archive = SemanticArchive(index_path)
    chunks = [ArchiveChunk(f"new:{number}", "chunk:1", f"resumable item {number}") for number in range(5)]

    def interrupted_input():
        yield chunks[0]
        yield chunks[1]
        yield chunks[2]
        raise RuntimeError("synthetic interruption after one checkpoint")

    with pytest.raises(RuntimeError, match="synthetic interruption"):
        archive.rebuild(interrupted_input())

    reopened = SemanticArchive(index_path)
    assert [item.source_ref for item in reopened.search("preserved")] == ["old:1"]
    assert reopened.search("resumable") == []
    with sqlite3.connect(index_path) as connection:
        assert connection.execute("SELECT COUNT(*) FROM chunks").fetchone() == (1,)
        assert connection.execute("SELECT COUNT(*) FROM rebuild_chunks").fetchone() == (2,)
        assert connection.execute("SELECT value FROM rebuild_state WHERE key='processed_count'").fetchone() == ("2",)

    reopened.rebuild(chunks)

    assert reopened.search("preserved") == []
    assert len(reopened.search("resumable")) == 5
    with sqlite3.connect(index_path) as connection:
        assert connection.execute("SELECT COUNT(*) FROM chunks").fetchone() == (5,)
        assert connection.execute("SELECT COUNT(*) FROM rebuild_chunks").fetchone() == (0,)
        assert connection.execute("SELECT COUNT(*) FROM rebuild_state").fetchone() == (0,)


def test_rebuild_prefix_mismatch_discards_only_checkpoint_and_keeps_complete_index(tmp_path, monkeypatch):
    from localvault import semantic_archive

    monkeypatch.setattr(semantic_archive, "_REBUILD_BATCH_SIZE", 2, raising=False)
    index_path = tmp_path / "derived.sqlite"
    archive = SemanticArchive(index_path)
    archive.upsert(ArchiveChunk("old:1", "chunk:1", "preserved complete index"))
    original = [ArchiveChunk(f"new:{number}", "chunk:1", f"original item {number}") for number in range(3)]

    def interrupted_input():
        yield original[0]
        yield original[1]
        raise RuntimeError("synthetic interruption after one checkpoint")

    with pytest.raises(RuntimeError, match="synthetic interruption"):
        archive.rebuild(interrupted_input())

    changed = [ArchiveChunk("new:changed", "chunk:1", "changed prefix item"), *original[1:]]
    with pytest.raises(ValueError, match="checkpoint input changed"):
        archive.rebuild(changed)

    assert [item.source_ref for item in archive.search("preserved")] == ["old:1"]
    with sqlite3.connect(index_path) as connection:
        assert connection.execute("SELECT COUNT(*) FROM chunks").fetchone() == (1,)
        assert connection.execute("SELECT COUNT(*) FROM rebuild_chunks").fetchone() == (0,)
        assert connection.execute("SELECT COUNT(*) FROM rebuild_state").fetchone() == (0,)

    archive.rebuild(changed)
    assert archive.search("preserved") == []
    assert [item.source_ref for item in archive.search("changed prefix")] == ["new:changed"]


def test_incremental_write_discards_pending_checkpoint_without_losing_complete_rows(tmp_path, monkeypatch):
    from localvault import semantic_archive

    monkeypatch.setattr(semantic_archive, "_REBUILD_BATCH_SIZE", 2, raising=False)
    index_path = tmp_path / "derived.sqlite"
    archive = SemanticArchive(index_path)
    archive.upsert(ArchiveChunk("old:1", "chunk:1", "preserved complete index"))
    chunks = [ArchiveChunk(f"new:{number}", "chunk:1", f"staged item {number}") for number in range(3)]

    def interrupted_input():
        yield chunks[0]
        yield chunks[1]
        raise RuntimeError("synthetic interruption after one checkpoint")

    with pytest.raises(RuntimeError, match="synthetic interruption"):
        archive.rebuild(interrupted_input())

    archive.upsert(ArchiveChunk("incremental:1", "chunk:1", "independent update"))

    assert [item.source_ref for item in archive.search("preserved")] == ["old:1"]
    assert [item.source_ref for item in archive.search("independent")] == ["incremental:1"]
    with sqlite3.connect(index_path) as connection:
        assert connection.execute("SELECT COUNT(*) FROM rebuild_chunks").fetchone() == (0,)
        assert connection.execute("SELECT COUNT(*) FROM rebuild_state").fetchone() == (0,)


def test_failed_rebuild_publication_keeps_previous_index_and_checkpoint(tmp_path, monkeypatch):
    from localvault import semantic_archive

    monkeypatch.setattr(semantic_archive, "_REBUILD_BATCH_SIZE", 2, raising=False)
    index_path = tmp_path / "derived.sqlite"
    archive = SemanticArchive(index_path)
    archive.upsert(ArchiveChunk("old:1", "chunk:1", "preserved complete index"))
    chunks = [
        ArchiveChunk(f"new:{number}", "chunk:1", f"vector publication item {number}", embedding=[1.0, 0.0])
        for number in range(3)
    ]

    def interrupted_input():
        yield chunks[0]
        yield chunks[1]
        raise RuntimeError("synthetic interruption after one checkpoint")

    with pytest.raises(RuntimeError, match="synthetic interruption"):
        archive.rebuild(interrupted_input())

    with sqlite3.connect(index_path) as connection:
        connection.execute(
            "CREATE TRIGGER reject_rebuild_publish BEFORE INSERT ON archive_state "
            "WHEN NEW.key = 'vector_dimension' "
            "BEGIN SELECT RAISE(ABORT, 'injected publish failure'); END"
        )

    with pytest.raises(sqlite3.IntegrityError, match="injected publish failure"):
        archive.rebuild(chunks)

    assert [item.source_ref for item in archive.search("preserved")] == ["old:1"]
    assert archive.search("publication") == []
    with sqlite3.connect(index_path) as connection:
        assert connection.execute("SELECT COUNT(*) FROM chunks").fetchone() == (1,)
        assert connection.execute("SELECT COUNT(*) FROM rebuild_chunks").fetchone() == (3,)
        assert connection.execute("SELECT value FROM rebuild_state WHERE key='processed_count'").fetchone() == ("3",)
        connection.execute("DROP TRIGGER reject_rebuild_publish")

    archive.rebuild(chunks)

    assert archive.search("preserved") == []
    assert len(archive.search("publication")) == 3


def test_vectors_reject_non_finite_values_and_dimension_changes(tmp_path):
    archive = SemanticArchive(tmp_path / "derived.sqlite")
    with pytest.raises(ValueError, match="finite"):
        archive.upsert(ArchiveChunk("doc:1", "chunk:1", "bad", embedding=[float("nan")]))

    archive.upsert(ArchiveChunk("doc:1", "chunk:1", "valid", embedding=[1.0, 0.0]))
    with pytest.raises(ValueError, match="dimension"):
        archive.upsert(ArchiveChunk("doc:2", "chunk:1", "bad dimension", embedding=[1.0]))
    with pytest.raises(ValueError, match="dimension"):
        archive.search("", query_embedding=[1.0])


def test_cosine_similarity_stays_finite_for_large_finite_vectors(tmp_path):
    archive = SemanticArchive(tmp_path / "derived.sqlite")
    archive.upsert(ArchiveChunk("doc:1", "chunk:1", "large vector", embedding=[1e308, 1e308]))

    result, = archive.search("", query_embedding=[1e308, 1e308])

    assert result.vector_score == pytest.approx(1.0)


def test_corrupt_stored_vector_fails_closed(tmp_path):
    index_path = tmp_path / "derived.sqlite"
    archive = SemanticArchive(index_path)
    archive.upsert(ArchiveChunk("doc:1", "chunk:1", "item", embedding=[1.0, 0.0]))
    with sqlite3.connect(index_path) as conn:
        conn.execute("UPDATE chunks SET embedding = ?", ("[NaN,0]",))

    with pytest.raises(ValueError, match="finite"):
        archive.search("", query_embedding=[1.0, 0.0])
    with pytest.raises(ValueError, match="finite"):
        archive.search("item")


def test_new_and_existing_index_and_wal_sidecars_are_private(tmp_path):
    index_path = tmp_path / "derived.sqlite"
    archive = SemanticArchive(index_path)
    archive.upsert(ArchiveChunk("fixture:1", "chunk:1", "synthetic private fixture"))

    _assert_private_path(tmp_path, is_directory=True)
    _assert_private_path(index_path)
    assert SemanticArchive(index_path).search("synthetic")

    connection = sqlite3.connect(index_path)
    try:
        assert connection.execute("PRAGMA journal_mode=WAL").fetchone()[0] == "wal"
        connection.execute("UPDATE chunks SET text = ?", ("synthetic private fixture updated",))
        connection.commit()
        wal_path = Path(f"{index_path}-wal")
        shm_path = Path(f"{index_path}-shm")
        assert wal_path.is_file()
        assert shm_path.is_file()
        _assert_private_path(wal_path)
        _assert_private_path(shm_path)
        assert SemanticArchive(index_path).search("updated")
    finally:
        connection.close()


@pytest.mark.skipif(os.name != "nt", reason="Windows ACL query behavior is platform-specific")
def test_semantic_archive_operations_do_not_hit_timed_out_powershell_acl_query(tmp_path, monkeypatch):
    from localvault import clone_runtime_security

    calls = []

    def timed_out_query(paths):
        calls.append(tuple(paths))
        raise subprocess.TimeoutExpired("powershell.exe", 15)

    monkeypatch.setattr(clone_runtime_security, "_query_acl_facts", timed_out_query)
    index_path = tmp_path / "derived.sqlite"

    try:
        archive = SemanticArchive(index_path)
        archive.upsert(ArchiveChunk("fixture:1", "chunk:1", "private Windows index"))
        assert archive.search("private")
    except PermissionError:
        pytest.fail("a PowerShell ACL timeout reached SemanticArchive initialization or operations")

    assert calls == []


def test_unprivate_directory_rejects_new_index_before_chunk_write(tmp_path):
    directory = tmp_path / "shared"
    directory.mkdir()
    _make_directory_unsafe(directory)
    index_path = directory / "derived.sqlite"

    with pytest.raises(PermissionError, match="private"):
        archive = SemanticArchive(index_path)
        archive.upsert(ArchiveChunk("fixture:1", "chunk:1", "sensitive synthetic fixture"))

    assert not index_path.exists()


def test_permission_change_fails_closed_before_existing_index_write(tmp_path):
    index_path = tmp_path / "derived.sqlite"
    archive = SemanticArchive(index_path)
    _make_directory_unsafe(tmp_path)

    with pytest.raises(PermissionError, match="private"):
        archive.upsert(ArchiveChunk("fixture:1", "chunk:1", "sensitive synthetic fixture"))

    if os.name == "nt":
        _set_windows_acl(tmp_path, is_directory=True)
    else:
        tmp_path.chmod(0o700)
    with sqlite3.connect(index_path) as connection:
        assert connection.execute("SELECT COUNT(*) FROM chunks").fetchone() == (0,)


@pytest.mark.skipif(os.name != "nt", reason="Windows ACL evidence is platform-specific")
@pytest.mark.parametrize(
    ("protected", "inheritance"),
    [(False, "ObjectInherit"), (True, "")],
)
def test_unverifiable_windows_directory_acl_fails_before_index_creation(tmp_path, monkeypatch, protected, inheritance):
    from localvault import semantic_archive

    index_path = tmp_path / "derived.sqlite"
    caller_sid = "S-1-5-21-1000-1000-1000-1000"

    def unverifiable_acl(paths):
        rows = []
        for candidate in map(Path, paths):
            is_directory = candidate == tmp_path
            exists = is_directory or candidate.exists()
            rows.append({
                "caller_sid": caller_sid,
                "expected_owner_sid": caller_sid,
                "exists": exists,
                "is_directory": is_directory,
                "owner_sid": caller_sid if exists else None,
                "protected": protected,
                "reparse": False,
                "rules": [{"sid": caller_sid, "allow": True, "inheritance": inheritance}] if exists else [],
            })
        return rows

    monkeypatch.setattr(semantic_archive, "_query_windows_acl_facts", unverifiable_acl)

    with pytest.raises(PermissionError, match="ACL"):
        SemanticArchive(index_path)

    assert not index_path.exists()


@pytest.mark.skipif(os.name != "nt", reason="Windows ACL evidence is platform-specific")
@pytest.mark.parametrize(
    ("mutation", "message"),
    [
        ("wrong_owner", "owned"),
        ("reparse", "reparse"),
        ("other_principal", "not private"),
        ("unapproved_token_owner", "token owner"),
    ],
)
def test_windows_storage_rejects_wrong_owner_reparse_and_unapproved_principal(tmp_path, monkeypatch, mutation, message):
    from localvault import semantic_archive

    index_path = tmp_path / "existing.sqlite"
    index_path.touch()
    caller_sid = "S-1-5-21-1000-1000-1000-1000"

    def acl_facts(paths):
        rows = []
        for candidate in map(Path, paths):
            exists = candidate == tmp_path or candidate == index_path or candidate.exists()
            is_directory = candidate == tmp_path
            rules = [
                {"sid": caller_sid, "allow": True, "inheritance": "ObjectInherit" if is_directory else ""},
                {"sid": "S-1-5-18", "allow": True, "inheritance": ""},
                {"sid": "S-1-5-32-544", "allow": True, "inheritance": ""},
            ] if exists else []
            rows.append({
                "caller_sid": caller_sid,
                "expected_owner_sid": caller_sid,
                "exists": exists,
                "is_directory": is_directory,
                "owner_sid": caller_sid if exists else None,
                "protected": True,
                "reparse": False,
                "rules": rules,
            })
        if mutation == "wrong_owner":
            rows[1]["owner_sid"] = "S-1-5-21-2000-2000-2000-2000"
        elif mutation == "reparse":
            rows[1]["reparse"] = True
        elif mutation == "unapproved_token_owner":
            rows[0]["expected_owner_sid"] = "S-1-5-21-3000-3000-3000-3000"
        else:
            rows[0]["rules"].append({"sid": "S-1-1-0", "allow": True, "inheritance": ""})
        return rows

    monkeypatch.setattr(semantic_archive, "_query_windows_acl_facts", acl_facts)

    with pytest.raises(PermissionError, match=message):
        semantic_archive._verify_windows_storage(index_path, create=False)


@pytest.mark.skipif(os.name != "nt", reason="Windows token ownership is platform-specific")
def test_windows_storage_accepts_confirmed_token_owner_for_elevated_process(tmp_path, monkeypatch):
    from localvault import semantic_archive

    index_path = tmp_path / "existing.sqlite"
    index_path.touch()
    caller_sid = "S-1-5-21-1000-1000-1000-1000"
    token_owner_sid = "S-1-5-32-544"

    def acl_facts(paths):
        rows = []
        for candidate in map(Path, paths):
            exists = candidate == tmp_path or candidate == index_path or candidate.exists()
            is_directory = candidate == tmp_path
            rows.append({
                "caller_sid": caller_sid,
                "expected_owner_sid": token_owner_sid,
                "exists": exists,
                "is_directory": is_directory,
                "owner_sid": token_owner_sid if exists else None,
                "protected": True,
                "reparse": False,
                "rules": [
                    {"sid": caller_sid, "allow": True, "inheritance": "ObjectInherit" if is_directory else ""},
                    {"sid": "S-1-5-18", "allow": True, "inheritance": ""},
                    {"sid": token_owner_sid, "allow": True, "inheritance": ""},
                ] if exists else [],
            })
        return rows

    monkeypatch.setattr(semantic_archive, "_query_windows_acl_facts", acl_facts)

    semantic_archive._verify_windows_storage(index_path, create=False)


@pytest.mark.skipif(os.name != "nt", reason="Windows reparse-point behavior is platform-specific")
def test_windows_reparse_parent_is_rejected_before_index_creation(tmp_path):
    target = tmp_path / "target"
    target.mkdir()
    junction = tmp_path / "junction"
    created = subprocess.run(
        ["cmd.exe", "/d", "/c", "mklink", "/J", str(junction), str(target)],
        capture_output=True,
        text=True,
        check=False,
    )
    if created.returncode:
        pytest.skip("the Windows test account cannot create a disposable junction")

    try:
        with pytest.raises(PermissionError, match="reparse point"):
            SemanticArchive(junction / "derived.sqlite")
        assert not (target / "derived.sqlite").exists()
    finally:
        junction.rmdir()
