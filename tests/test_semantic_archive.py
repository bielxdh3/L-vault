import sqlite3

import pytest

from localvault.semantic_archive import ArchiveChunk, SemanticArchive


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
