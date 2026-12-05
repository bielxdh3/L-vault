from __future__ import annotations

import json

from typer.testing import CliRunner

from localvault import cli
from localvault.semantic_archive import SearchResult
from localvault.semantic_catalog import SemanticSearchReport


def test_semantic_search_cli_emits_provenance_and_retrieval_signals(monkeypatch, tmp_path):
    expected = SearchResult(
        source_ref="file:17",
        chunk_id="chunk-000002",
        text="A domestic feline rests near the window.",
        metadata={"filename": "notes.txt", "source_sha256": "synthetic-hash"},
        score=0.84,
        lexical_score=0.5,
        vector_score=0.98,
        evidence="hybrid",
    )
    observed = {}

    def fake_search(root, query, *, options, top_k):
        observed.update(root=root, query=query, options=options, top_k=top_k)
        return SemanticSearchReport((expected,), "embedded")

    monkeypatch.setattr(cli, "load_config", lambda _root: {"semantic_archive": {"semantic_enabled": True}})
    monkeypatch.setattr(cli, "search_semantic_indexes", fake_search)

    result = CliRunner().invoke(cli.app, ["semantic-search", "feline", "--root", str(tmp_path), "--top-k", "2"])

    assert result.exit_code == 0
    payload = json.loads(result.output)
    assert observed == {
        "root": tmp_path,
        "query": "feline",
        "options": {"semantic_enabled": True},
        "top_k": 2,
    }
    assert payload["embedding_status"] == "embedded"
    assert payload["results"][0] == {
        "source_ref": "file:17",
        "chunk_id": "chunk-000002",
        "score": 0.84,
        "evidence": "hybrid",
        "lexical_score": 0.5,
        "vector_score": 0.98,
        "text": "A domestic feline rests near the window.",
        "metadata": {"filename": "notes.txt", "source_sha256": "synthetic-hash"},
    }
