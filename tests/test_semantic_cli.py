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
    assert payload["index_status"] == "ready"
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


def test_semantic_search_cli_distinguishes_a_disabled_index_from_no_matches(tmp_path):
    result = CliRunner().invoke(cli.app, ["semantic-search", "feline", "--root", str(tmp_path)])

    assert result.exit_code == 0, result.output
    payload = json.loads(result.output)
    assert payload["status"] == "no_results"
    assert payload["index_status"] == "disabled"
    assert payload["results"] == []


def test_semantic_search_cli_reports_an_unreadable_index(tmp_path, monkeypatch):
    monkeypatch.setattr(
        cli,
        "search_semantic_indexes",
        lambda *_args, **_kwargs: SemanticSearchReport(
            (),
            "disabled",
            "",
            ("semantic_index_unavailable",),
            index_status="unavailable",
        ),
    )
    monkeypatch.setattr(cli, "load_config", lambda _root: {"semantic_archive": {"text_index_enabled": True}})

    result = CliRunner().invoke(cli.app, ["semantic-search", "feline", "--root", str(tmp_path)])

    assert result.exit_code == 0, result.output
    payload = json.loads(result.output)
    assert payload["status"] == "no_results"
    assert payload["index_status"] == "unavailable"
    assert payload["results"] == []


def test_semantic_search_cli_reports_a_missing_index_when_indexing_is_enabled(tmp_path, monkeypatch):
    monkeypatch.setattr(
        cli,
        "load_config",
        lambda _root: {"semantic_archive": {"text_index_enabled": True}},
    )

    result = CliRunner().invoke(cli.app, ["semantic-search", "feline", "--root", str(tmp_path)])

    assert result.exit_code == 0, result.output
    payload = json.loads(result.output)
    assert payload["status"] == "no_results"
    assert payload["index_status"] == "missing"
    assert payload["results"] == []
