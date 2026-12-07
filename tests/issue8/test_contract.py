from __future__ import annotations

import json
import os
from pathlib import Path
import re
import runpy

import yaml


HERE = Path(__file__).parent
ROOT = HERE.parents[1]


def test_corpus_declares_disjoint_concept_queries_and_expected_sources():
    corpus = json.loads((HERE / "corpus.json").read_text(encoding="utf-8"))
    assert corpus["provenance"].startswith("synthetic")
    assert len(corpus["documents"]) >= 6
    documents = {item["source_ref"]: item["text"] for item in corpus["documents"]}
    assert len(documents) == len(corpus["documents"])
    assert len(corpus["queries"]) >= 3
    for query in corpus["queries"]:
        query_terms = set(re.findall(r"\w+", query["text"].casefold()))
        assert query["expected_top_k"]
        assert set(query["expected_top_k"]) <= documents.keys()
        for source_ref in query["expected_top_k"]:
            source_terms = set(re.findall(r"\w+", documents[source_ref].casefold()))
            if not query.get("minimum_hybrid_results"):
                assert query_terms.isdisjoint(source_terms), query["name"]


def test_compose_is_offline_and_uses_only_scoped_bind_mounts():
    compose = yaml.safe_load((HERE / "compose.yaml").read_text(encoding="utf-8"))
    service = compose["services"]["semantic-e2e"]
    assert service["build"]["context"] == "."
    assert service["build"]["dockerfile"] == "tests/issue8/Dockerfile"
    assert service["network_mode"] == "none"
    assert service.get("privileged", False) is False
    assert service.get("cap_drop") == ["ALL"]
    assert "no-new-privileges:true" in service["security_opt"]
    assert "/run-data:rw,noexec,nosuid,size=256m,mode=0711" in service["tmpfs"]
    assert all(mount.get("target") != "/run-data" for mount in service["volumes"])
    assert not compose.get("volumes")
    model_mount = next(mount for mount in service["volumes"] if mount["target"] == "/models")
    assert model_mount["type"] == "bind" and model_mount["read_only"] is True
    host_path = (ROOT / model_mount["source"]).resolve()
    assert host_path.is_relative_to(HERE.resolve())
    assert not any("docker.sock" in str(mount).casefold() for mount in service["volumes"])


def test_unprivileged_probe_checks_tmpfs_root_listing_and_creation(monkeypatch, capsys):
    runner = runpy.run_path(str(HERE / "run_e2e.py"))
    run_data = runner["RUN"]

    monkeypatch.setattr(os, "geteuid", lambda: 10002, raising=False)
    monkeypatch.setattr(os, "scandir", lambda path: (_ for _ in ()).throw(PermissionError()))
    monkeypatch.setattr(os, "open", lambda *args, **kwargs: (_ for _ in ()).throw(PermissionError()))

    assert runner["_probe"]([str(run_data)]) == 0
    result = json.loads(capsys.readouterr().out)
    assert result == {
        "uid": 10002,
        "denied": {"tmpfs_root_list": True, "tmpfs_root_create": True},
    }


def test_runner_removes_and_verifies_only_its_compose_resources():
    runner = (HERE / "run-e2e.ps1").read_text(encoding="utf-8").casefold()
    assert "finally" in runner
    assert "function invoke-dockercommand" in runner
    assert "$erroractionpreference = 'continue'" in runner
    assert "$exitcode = $lastexitcode" in runner
    assert "$psnativecommanduseerroractionpreference = $false" in runner
    assert "$compose + @('--progress', 'plain', 'build')" in runner
    assert "$compose + @('down', '--remove-orphans', '--volumes')" in runner
    assert "@('ps', '-a', '-q', '--filter'," in runner
    assert "@('volume', 'ls', '-q', '--filter'," in runner
    assert "com.docker.compose.project=$project" in runner


def test_fixture_ownership_moves_after_root_setup_and_snapshot():
    source = (HERE / "run_e2e.py").read_text(encoding="utf-8")
    setup = source.split("def _prepare_fixtures() -> None:", 1)[1].split(
        "\n\ndef _permission_facts", 1
    )[0]
    snapshot_at = setup.index("_prepare_existing_snapshot()")
    assert setup.index("db.init_db(database_path)") < snapshot_at
    assert snapshot_at < setup.index("os.chown(")
    assert setup.count("os.chown(") == 2


def test_semantic_index_fixture_is_inside_generated_vault_root():
    source = (HERE / "run_e2e.py").read_text(encoding="utf-8")
    assert 'ROOT = RUN / "vaultroot"' in source
    assert 'INDEX_DIR = ROOT / "index" / "semantic"' in source


def test_model_manifest_pins_public_weights_and_records_license_and_sha256():
    manifest = json.loads((HERE / "model-manifest.json").read_text(encoding="utf-8"))
    assert manifest["repository"] == "sentence-transformers/all-MiniLM-L6-v2"
    assert re.fullmatch(r"[0-9a-f]{40}", manifest["revision"])
    assert manifest["license"] == "Apache-2.0"
    assert manifest["source"].startswith("https://huggingface.co/")
    assert manifest["files"]
    assert all(re.fullmatch(r"[0-9a-f]{64}", item["sha256"]) for item in manifest["files"])


def test_documentation_explains_linux_acl_boundary_and_captures_run_results():
    docs = (ROOT / "docs" / "issue-8-docker-e2e.md").read_text(encoding="utf-8").casefold()
    assert "linux" in docs and "windows" in docs and "acl" in docs
    assert "archived" in docs and "sha-256" in docs
    assert "docker compose" in docs and "actual docker result" in docs


def test_runtime_acceptance_proves_resume_scale_and_independent_media_controls(tmp_path, monkeypatch):
    from localvault import semantic_archive

    monkeypatch.setattr(semantic_archive, "_verify_private_storage", lambda path, create=False: None)
    runner = runpy.run_path(str(HERE / "run_e2e.py"))
    rebuild = runner.get("_exercise_rebuild_acceptance")
    media = runner.get("_exercise_media_controls")
    assert callable(rebuild), "Docker scenario must execute rebuild acceptance"
    assert callable(media), "Docker scenario must execute media-control acceptance"

    index_dir = tmp_path / "index"
    index_dir.mkdir()
    rebuild_result = rebuild(index_dir)
    assert rebuild_result["scale"] == {
        "rows": 8192,
        "maximum_rebuild_batch_rows": 64,
        "vectorless_staging_scan_calls": 0,
        "vector_dimension": 2,
    }
    assert rebuild_result["resume"] == {
        "input_rows": 8192,
        "maximum_rebuild_batch_rows": 64,
        "checkpoint_rows_after_interruption": 64,
        "existing_index_preserved_after_interruption": True,
        "published_rows_after_resume": 8192,
        "staging_rows_after_resume": 0,
    }

    vault_root = tmp_path / "vaultroot"
    (vault_root / "vault").mkdir(parents=True)
    media_result = media(vault_root, index_dir)
    assert media_result["ocr_only"]["status"] == "indexed"
    assert media_result["ocr_only"]["embedding_present"] is False
    assert media_result["ocr_only"]["transcription_disabled"] == "disabled"
    assert media_result["transcription_only"]["status"] == "indexed"
    assert media_result["transcription_only"]["embedding_present"] is False
    assert media_result["transcription_only"]["ocr_disabled"] == "disabled"
    assert media_result["disabled"] == {"ocr": "disabled", "transcription": "disabled"}
    assert media_result["unsupported"] == {
        "status": "unsupported",
        "reason": "unsupported_media_type",
        "engine_invoked": False,
    }
