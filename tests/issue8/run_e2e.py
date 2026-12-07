from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import sqlite3
import stat
import subprocess
import sys

from localvault import db, semantic_archive
from localvault.config import default_config
from localvault.semantic_archive import ArchiveChunk, SemanticArchive, _verify_private_storage
from localvault.semantic_catalog import rebuild_catalog_index, search_semantic_indexes
from localvault.semantic_media import MediaProcessingConfig, MediaSource, process_media


RUN = Path("/run-data")
ROOT = RUN / "vaultroot"
BACKUPS = RUN / "backups"
INDEX_DIR = ROOT / "index" / "semantic"
INDEX_PATH = INDEX_DIR / "text.sqlite"
CORPUS_PATH = Path("/opt/issue8/corpus.json")
MODEL_PATH = Path("/models/model.onnx")
EMBEDDER = Path("/opt/issue8/embedder.py")
OWNER_UID = 10001
DENIED_UID = 10002
SIDECARS = ("-journal", "-wal", "-shm")


def _switch_identity(uid: int, gid: int) -> None:
    os.setgroups([])
    os.setgid(gid)
    os.setuid(uid)


def _run_as(uid: int, arguments: list[str], *, stdin=None, stdout=None, stderr=None):
    return subprocess.Popen(
        arguments,
        stdin=stdin,
        stdout=stdout,
        stderr=stderr,
        text=True,
        preexec_fn=lambda: _switch_identity(uid, uid),
    )


def _json_line(process: subprocess.Popen) -> dict[str, object]:
    line = process.stdout.readline() if process.stdout else ""
    if not line:
        stderr = process.stderr.read() if process.stderr else ""
        process.wait(timeout=5)
        raise RuntimeError(f"scenario child exited before evidence: {stderr.strip()}")
    value = json.loads(line)
    if not isinstance(value, dict):
        raise RuntimeError("scenario child emitted invalid evidence")
    return value


def _load_corpus() -> dict[str, object]:
    corpus = json.loads(CORPUS_PATH.read_text(encoding="utf-8"))
    if not str(corpus.get("provenance", "")).startswith("synthetic"):
        raise RuntimeError("fixture provenance is missing")
    return corpus


def _backup_snapshot() -> dict[str, object]:
    snapshot: dict[str, object] = {}
    for path in sorted(BACKUPS.iterdir(), key=lambda item: item.name):
        if not path.is_file() or path.is_symlink():
            raise RuntimeError("unexpected non-file in synthetic backup fixture")
        data = path.read_bytes()
        info = path.stat(follow_symlinks=False)
        snapshot[path.name] = {
            "sha256": hashlib.sha256(data).hexdigest(),
            "size": len(data),
            "mode": stat.S_IMODE(info.st_mode),
            "mtime_ns": info.st_mtime_ns,
        }
    return snapshot


def _assert_private_fixture_mode(mode: int) -> None:
    if mode & 0o077:
        raise RuntimeError("backup fixture permissions are too broad")


def _verify_fixture_backups(backups: Path, corpus: dict[str, object]) -> dict[str, object]:
    if backups.is_symlink() or not backups.is_dir():
        raise RuntimeError("synthetic backup directory is not readable")
    if os.name == "posix":
        _assert_private_fixture_mode(stat.S_IMODE(backups.stat(follow_symlinks=False).st_mode))
    manifest_path = backups / "backup-metadata.json"
    if manifest_path.is_symlink() or not manifest_path.is_file():
        raise RuntimeError("synthetic backup metadata is not readable")
    if os.name == "posix":
        _assert_private_fixture_mode(stat.S_IMODE(manifest_path.stat(follow_symlinks=False).st_mode))
    manifest_bytes = manifest_path.read_bytes()
    manifest = json.loads(manifest_bytes)
    if not isinstance(manifest, dict):
        raise RuntimeError("synthetic backup metadata is invalid")
    documents = {
        str(document["source_ref"]): str(document["text"]).encode("utf-8")
        for document in corpus["documents"]
    }
    records = manifest.get("records")
    if (manifest.get("schema") != 1 or manifest.get("provenance") != corpus.get("provenance")
            or not isinstance(records, list) or len(records) != len(documents)):
        raise RuntimeError("synthetic backup metadata is invalid")

    verified: dict[str, str] = {}
    seen_sources: set[str] = set()
    for record in records:
        if not isinstance(record, dict):
            raise RuntimeError("synthetic backup metadata is invalid")
        source_ref = str(record.get("source_ref", ""))
        parts = source_ref.split(":", 1)
        if len(parts) != 2 or parts[0] != "file" or source_ref in seen_sources or source_ref not in documents:
            raise RuntimeError("synthetic backup metadata is invalid")
        try:
            file_id = int(parts[1])
        except ValueError as error:
            raise RuntimeError("synthetic backup metadata is invalid") from error
        if file_id < 1:
            raise RuntimeError("synthetic backup metadata is invalid")
        backup_path = backups / f"{file_id:02d}.bin"
        if backup_path.is_symlink() or not backup_path.is_file():
            raise RuntimeError("backup fixture does not match its manifest")
        if os.name == "posix":
            _assert_private_fixture_mode(stat.S_IMODE(backup_path.stat(follow_symlinks=False).st_mode))
        content = backup_path.read_bytes()
        digest = hashlib.sha256(content).hexdigest()
        if (content != documents[source_ref] or type(record.get("size")) is not int
                or record["size"] != len(content) or record.get("sha256") != digest):
            raise RuntimeError("backup fixture does not match its manifest")
        verified[backup_path.name] = digest
        seen_sources.add(source_ref)
    if seen_sources != documents.keys():
        raise RuntimeError("synthetic backup metadata is invalid")
    return {
        "files": len(verified),
        "sha256_by_file": verified,
        "metadata_sha256": hashlib.sha256(manifest_bytes).hexdigest(),
    }


def _catalog_snapshot() -> list[tuple[object, ...]]:
    with db.connect(ROOT / "db" / "localvault.sqlite") as connection:
        return [tuple(row) for row in connection.execute(
            "SELECT id,sha256,path,size,mime_type,media_type,source FROM files ORDER BY id"
        )]


def _index_options() -> dict[str, object]:
    options = default_config(ROOT)["semantic_archive"]
    options.update({
        "text_index_enabled": True,
        "semantic_enabled": True,
        "embedding_executable": str(EMBEDDER),
        "embedding_model": str(MODEL_PATH),
        "index_dir": str(INDEX_DIR),
    })
    return options


def _search_all(options: dict[str, object], *, only_first: bool = False) -> list[dict[str, object]]:
    corpus = _load_corpus()
    evidence: list[dict[str, object]] = []
    queries = corpus["queries"][:1] if only_first else corpus["queries"]
    for query in queries:
        expected = list(query["expected_top_k"])
        report = search_semantic_indexes(ROOT, query["text"], options=options, top_k=len(expected))
        actual = list(report.results)
        sources = [item.source_ref for item in actual]
        if report.embedding_status != "embedded" or report.warnings:
            raise RuntimeError(f"query did not complete with a real local embedding: {query['name']}")
        if len(actual) != len(expected) or set(sources) != set(expected):
            raise RuntimeError(f"top-k sources differ for {query['name']}: {sources}")
        vector_count = sum(item.vector_score is not None for item in actual)
        hybrid_count = sum(item.evidence == "hybrid" for item in actual)
        if vector_count < int(query.get("minimum_vector_results", 0)):
            raise RuntimeError(f"vector evidence missing for {query['name']}")
        if hybrid_count < int(query.get("minimum_hybrid_results", 0)):
            raise RuntimeError(f"hybrid evidence missing for {query['name']}")
        if any(not item.metadata.get("embedding_model_sha256") for item in actual):
            raise RuntimeError(f"model digest absent from results for {query['name']}")
        evidence.append({
            "name": query["name"],
            "expected_top_k": expected,
            "actual_top_k": sources,
            "evidence": [item.evidence for item in actual],
            "vector_results": vector_count,
            "hybrid_results": hybrid_count,
        })
    return evidence


def _exercise_rebuild_acceptance(index_dir: Path) -> dict[str, object]:
    index_dir.mkdir(parents=True, exist_ok=True)
    batch_size = semantic_archive._REBUILD_BATCH_SIZE
    if batch_size > 64:
        raise RuntimeError("semantic rebuild batch exceeds the 64-row acceptance bound")

    scale_path = index_dir / "scale.sqlite"
    scale_archive = SemanticArchive(scale_path)
    scan_calls = 0
    clear_unused_dimension = SemanticArchive._clear_unused_dimension

    def count_staging_scans(connection, *, staging: bool = False) -> None:
        nonlocal scan_calls
        scan_calls += 1
        clear_unused_dimension(connection, staging=staging)

    SemanticArchive._clear_unused_dimension = staticmethod(count_staging_scans)
    try:
        scale_chunks = [
            *[ArchiveChunk(f"scale:plain:{number}", "chunk:1", f"ordinary archive record {number}")
              for number in range(4096)],
            ArchiveChunk("scale:vector", "chunk:1", "single vector record", embedding=[1.0, 0.0]),
            *[ArchiveChunk(f"scale:tail:{number}", "chunk:1", f"later archive record {number}")
              for number in range(4095)],
        ]
        scale_archive.rebuild(scale_chunks)
    finally:
        SemanticArchive._clear_unused_dimension = staticmethod(clear_unused_dimension)

    with sqlite3.connect(scale_path) as connection:
        scale_rows = connection.execute("SELECT COUNT(*) FROM chunks").fetchone()[0]
        vector_dimension = connection.execute(
            "SELECT value FROM archive_state WHERE key='vector_dimension'"
        ).fetchone()[0]
    if scale_rows != 8192 or scan_calls != 0 or vector_dimension != "2":
        raise RuntimeError("8192-row rebuild exceeded its vectorless staging-scan bound")

    resume_path = index_dir / "resume.sqlite"
    resume_archive = SemanticArchive(resume_path)
    resume_archive.upsert(ArchiveChunk("existing:1", "chunk:1", "previous complete archive marker"))
    resume_chunks = [
        ArchiveChunk(f"resume:{number}", "chunk:1", f"resumable synthetic record {number}")
        for number in range(8192)
    ]

    def interrupted_input():
        yield from resume_chunks[:batch_size + 1]
        raise RuntimeError("synthetic interruption after one full rebuild batch")

    try:
        resume_archive.rebuild(interrupted_input())
    except RuntimeError as exc:
        if str(exc) != "synthetic interruption after one full rebuild batch":
            raise
    else:
        raise RuntimeError("synthetic rebuild input did not interrupt")

    with sqlite3.connect(resume_path) as connection:
        checkpoint_rows = connection.execute("SELECT COUNT(*) FROM rebuild_chunks").fetchone()[0]
    previous_preserved = [item.source_ref for item in resume_archive.search("previous complete archive marker")] == ["existing:1"]
    if checkpoint_rows != batch_size or not previous_preserved:
        raise RuntimeError("interrupted rebuild did not retain one bounded checkpoint and the prior index")

    SemanticArchive(resume_path).rebuild(resume_chunks)
    with sqlite3.connect(resume_path) as connection:
        published_rows = connection.execute("SELECT COUNT(*) FROM chunks").fetchone()[0]
        staging_rows = connection.execute("SELECT COUNT(*) FROM rebuild_chunks").fetchone()[0]
    if published_rows != 8192 or staging_rows != 0:
        raise RuntimeError("resumable rebuild did not publish its complete input")

    return {
        "scale": {
            "rows": scale_rows,
            "maximum_rebuild_batch_rows": batch_size,
            "vectorless_staging_scan_calls": scan_calls,
            "vector_dimension": int(vector_dimension),
        },
        "resume": {
            "input_rows": len(resume_chunks),
            "maximum_rebuild_batch_rows": batch_size,
            "checkpoint_rows_after_interruption": checkpoint_rows,
            "existing_index_preserved_after_interruption": previous_preserved,
            "published_rows_after_resume": published_rows,
            "staging_rows_after_resume": staging_rows,
        },
    }


def _exercise_media_controls(
    vault_root: Path,
    index_dir: Path,
    embedding_executable: Path | None = None,
    embedding_model: Path | None = None,
) -> dict[str, object]:
    media_dir = vault_root / "vault" / "acceptance-media"
    media_dir.mkdir(parents=True, exist_ok=True)
    index_dir.mkdir(parents=True, exist_ok=True)
    ocr_engine = index_dir / "synthetic-ocr-engine"
    transcription_engine = index_dir / "synthetic-transcription-engine"
    transcription_model = index_dir / "synthetic-transcription-model"
    for path in (ocr_engine, transcription_engine, transcription_model):
        path.write_bytes(b"synthetic issue-8 acceptance fixture\n")

    def source(name: str, source_ref: str, content: bytes) -> MediaSource:
        path = media_dir / name
        path.write_bytes(content)
        os.chmod(path, 0o600)
        return MediaSource(
            source_ref,
            path,
            "synthetic",
            expected_sha256=hashlib.sha256(content).hexdigest(),
        )

    photo = source("synthetic-photo.jpg", "synthetic:photo:1", b"synthetic photo fixture\n")
    audio = source("synthetic-audio.wav", "synthetic:audio:1", b"synthetic audio fixture\n")
    unsupported = source("synthetic-unknown.bin", "synthetic:unknown:1", b"unsupported fixture\n")
    runner_calls = 0

    def synthetic_engine(arguments, **options):
        nonlocal runner_calls
        runner_calls += 1
        if Path(arguments[0]) == ocr_engine:
            options["stdout"].write(b"fictional cold storage label text\n")
        elif Path(arguments[0]) == transcription_engine:
            output_dir = Path(arguments[arguments.index("--output_dir") + 1])
            (output_dir / "media.txt").write_text("fictional spoken recovery note\n", encoding="utf-8")
        else:
            raise RuntimeError("unexpected synthetic media engine")
        return subprocess.CompletedProcess(arguments, 0)

    unsupported_before = runner_calls
    unsupported_result = process_media(
        unsupported,
        vault_root=vault_root,
        config=MediaProcessingConfig(index_dir=index_dir, ocr_enabled=True, transcription_enabled=True),
        temporary_root=index_dir,
        runner=synthetic_engine,
    )
    unsupported_engine_invoked = runner_calls != unsupported_before
    if unsupported_result.status != "unsupported" or unsupported_engine_invoked:
        raise RuntimeError("unsupported media was not rejected before invoking a processor")

    ocr_config = MediaProcessingConfig(
        index_dir=index_dir,
        semantic_enabled=False,
        ocr_enabled=True,
        ocr_executable=ocr_engine,
        transcription_enabled=False,
    )
    ocr_result = process_media(
        photo, vault_root=vault_root, config=ocr_config, temporary_root=index_dir, runner=synthetic_engine
    )
    transcription_disabled = process_media(
        audio, vault_root=vault_root, config=ocr_config, temporary_root=index_dir, runner=synthetic_engine
    )

    semantic_enabled = embedding_executable is not None and embedding_model is not None
    transcription_config = MediaProcessingConfig(
        index_dir=index_dir,
        semantic_enabled=semantic_enabled,
        embedding_executable=embedding_executable,
        embedding_model=embedding_model,
        ocr_enabled=False,
        transcription_enabled=True,
        transcription_executable=transcription_engine,
        transcription_model=transcription_model,
    )
    transcription_result = process_media(
        audio, vault_root=vault_root, config=transcription_config,
        temporary_root=index_dir, runner=synthetic_engine,
    )
    ocr_disabled = process_media(
        photo, vault_root=vault_root, config=transcription_config,
        temporary_root=index_dir, runner=synthetic_engine,
    )
    all_disabled = MediaProcessingConfig(index_dir=index_dir)
    disabled_ocr = process_media(
        photo, vault_root=vault_root, config=all_disabled, temporary_root=index_dir, runner=synthetic_engine
    )
    disabled_transcription = process_media(
        audio, vault_root=vault_root, config=all_disabled, temporary_root=index_dir, runner=synthetic_engine
    )
    if any(item.status != "indexed" for item in (ocr_result, transcription_result)):
        raise RuntimeError("enabled synthetic processor did not produce an indexed result")
    if any(item.status != "disabled" for item in (
        transcription_disabled, ocr_disabled, disabled_ocr, disabled_transcription
    )):
        raise RuntimeError("disabled processor ran instead of returning its disabled state")
    if transcription_result.chunk is None or ocr_result.chunk is None:
        raise RuntimeError("enabled processor omitted its derived chunk")
    if semantic_enabled != (transcription_result.chunk.embedding is not None):
        raise RuntimeError("semantic processing did not follow its independent setting")
    if ocr_result.chunk.embedding is not None:
        raise RuntimeError("OCR unexpectedly invoked semantic embedding while semantic processing was disabled")

    return {
        "ocr_only": {
            "status": ocr_result.status,
            "embedding_present": ocr_result.chunk.embedding is not None,
            "transcription_disabled": transcription_disabled.status,
        },
        "transcription_only": {
            "status": transcription_result.status,
            "embedding_present": transcription_result.chunk.embedding is not None,
            "semantic_enabled": semantic_enabled,
            "ocr_disabled": ocr_disabled.status,
        },
        "disabled": {"ocr": disabled_ocr.status, "transcription": disabled_transcription.status},
        "unsupported": {
            "status": unsupported_result.status,
            "reason": unsupported_result.reason,
            "engine_invoked": unsupported_engine_invoked,
        },
    }


def _derived_paths() -> list[Path]:
    return [INDEX_PATH, *(Path(f"{INDEX_PATH}{suffix}") for suffix in SIDECARS)]


def _remove_derived_only() -> list[str]:
    removed: list[str] = []
    for path in _derived_paths():
        if path.is_file() or path.is_symlink():
            if path.is_symlink() or not path.is_file():
                raise RuntimeError("derived index family contains an unexpected path type")
            path.unlink()
            removed.append(path.name)
    return removed


def _prepare_fixtures() -> None:
    corpus = _load_corpus()
    (ROOT / "vault").mkdir(parents=True, exist_ok=True)
    (ROOT / "db").mkdir(parents=True, exist_ok=True)
    BACKUPS.mkdir(parents=True, exist_ok=True)
    INDEX_DIR.mkdir(parents=True, exist_ok=True)
    for private_dir in (ROOT / "vault", ROOT / "db", BACKUPS):
        os.chmod(private_dir, 0o700)
    os.chmod(INDEX_DIR, 0o700)

    database_path = ROOT / "db" / "localvault.sqlite"
    db.init_db(database_path)
    records: list[dict[str, object]] = []
    with db.connect(database_path) as connection:
        for document in corpus["documents"]:
            source_ref = str(document["source_ref"])
            file_id = int(source_ref.split(":", 1)[1])
            content = str(document["text"]).encode("utf-8")
            relative = f"documents/{file_id:02d}-{document['filename']}"
            vault_path = ROOT / "vault" / relative
            vault_path.parent.mkdir(parents=True, exist_ok=True)
            os.chmod(vault_path.parent, 0o700)
            vault_path.write_bytes(content)
            os.chmod(vault_path, 0o600)
            digest = hashlib.sha256(content).hexdigest()
            connection.execute(
                "INSERT INTO files (sha256,path,media_type,mime_type,size,source) VALUES (?,?,?,?,?,?)",
                (digest, str(vault_path), "document", "text/markdown", len(content), "issue8-synthetic"),
            )
            backup_path = BACKUPS / f"{file_id:02d}.bin"
            backup_path.write_bytes(content)
            os.chmod(backup_path, 0o600)
            records.append({
                "source_ref": source_ref,
                "filename": document["filename"],
                "sha256": digest,
                "size": len(content),
                "media_type": "document",
                "mime_type": "text/markdown",
                "fixture_source": "synthetic issue-8 corpus",
            })
    os.chmod(database_path, 0o600)
    manifest = json.dumps({"schema": 1, "provenance": corpus["provenance"], "records": records},
                          ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
    (BACKUPS / "backup-metadata.json").write_bytes(manifest)
    os.chmod(BACKUPS / "backup-metadata.json", 0o600)
    _prepare_existing_snapshot()
    for private_dir in (ROOT / "vault", ROOT / "db", BACKUPS, INDEX_DIR):
        paths = sorted(private_dir.rglob("*"), key=lambda path: len(path.parts), reverse=True)
        for path in paths:
            os.chown(path, OWNER_UID, OWNER_UID)
        os.chown(private_dir, OWNER_UID, OWNER_UID)


def _permission_facts() -> dict[str, object]:
    root_info = RUN.stat(follow_symlinks=False)
    root_mode = stat.S_IMODE(root_info.st_mode)
    if root_info.st_uid != 0 or root_mode != 0o711:
        raise RuntimeError(f"unexpected tmpfs root owner/mode: {root_info.st_uid}/{root_mode:04o}")
    root_access = {
        "uid": root_info.st_uid,
        "mode": f"{root_mode:04o}",
        "intended_uid": OWNER_UID,
        "intended_uid_traverse": os.access(RUN, os.X_OK),
        "intended_uid_list": os.access(RUN, os.R_OK),
        "intended_uid_create": os.access(RUN, os.W_OK),
    }
    if (not root_access["intended_uid_traverse"] or root_access["intended_uid_list"]
            or root_access["intended_uid_create"]):
        raise RuntimeError("intended UID does not have the expected tmpfs root access")

    _verify_private_storage(INDEX_PATH)
    paths = [INDEX_DIR, INDEX_PATH, *(path for path in _derived_paths()[1:] if path.exists())]
    facts: list[dict[str, object]] = []
    for path in paths:
        info = path.stat(follow_symlinks=False)
        if info.st_uid != os.geteuid():
            raise RuntimeError(f"unexpected owner for {path.name}")
        mode = stat.S_IMODE(info.st_mode)
        expected = 0o700 if path == INDEX_DIR else 0o600
        if mode != expected:
            raise RuntimeError(f"unexpected mode for {path.name}: {mode:o}")
        if path.is_dir():
            list(path.iterdir())
        else:
            with path.open("rb") as handle:
                handle.read(1)
        facts.append({"name": path.name, "uid": info.st_uid, "mode": f"{mode:04o}", "owner_access": True})
    return {"tmpfs_root": root_access, "uid": os.geteuid(), "paths": facts}


def _worker() -> int:
    if os.geteuid() != OWNER_UID:
        raise RuntimeError("semantic-index scenario did not run as the intended unprivileged UID")
    baseline = _prepare_existing_snapshot()
    options = _index_options()
    first = rebuild_catalog_index(ROOT, options=options)
    if not first.published or first.indexed_count != 12:
        raise RuntimeError(f"initial semantic rebuild failed: {first}")
    initial_queries = _search_all(options)
    after_initial = _assert_unchanged(baseline, "initial indexing")

    corrupt_bytes = b"issue8 disposable semantic index corruption\n"
    INDEX_PATH.write_bytes(corrupt_bytes)
    corrupt_digest = hashlib.sha256(INDEX_PATH.read_bytes()).hexdigest()
    removed_corrupt = _remove_derived_only()
    recovered = rebuild_catalog_index(ROOT, options=options)
    if not recovered.published or recovered.indexed_count != 12:
        raise RuntimeError(f"rebuild after disposable-index corruption failed: {recovered}")
    recovered_query = _search_all(options, only_first=True)[0]
    after_corruption = _assert_unchanged(baseline, "rebuild after disposable-index corruption")

    removed_deleted = _remove_derived_only()
    deleted_rebuild = rebuild_catalog_index(ROOT, options=options)
    if not deleted_rebuild.published or deleted_rebuild.indexed_count != 12:
        raise RuntimeError(f"rebuild after disposable-index deletion failed: {deleted_rebuild}")
    final_queries = _search_all(options)
    after_deletion = _assert_unchanged(baseline, "rebuild after disposable-index deletion")

    rebuild_acceptance = _exercise_rebuild_acceptance(INDEX_DIR)
    media_acceptance = _exercise_media_controls(ROOT, INDEX_DIR, EMBEDDER, MODEL_PATH)
    after_acceptance = _assert_unchanged(baseline, "resume, scale, and processor acceptance")

    held = sqlite3.connect(INDEX_PATH, timeout=5.0)
    held.execute("PRAGMA journal_mode=WAL")
    held.execute("BEGIN IMMEDIATE")
    held.execute("INSERT OR REPLACE INTO archive_state (key,value) VALUES ('issue8-permission-probe','active')")
    facts = _permission_facts()
    sidecar_paths = [str(path) for path in _derived_paths()[1:] if path.exists()]
    if not {"-wal", "-shm"} <= {Path(path).name[len(INDEX_PATH.name):] for path in sidecar_paths}:
        held.rollback()
        held.close()
        raise RuntimeError("SQLite WAL and shared-memory sidecars were not both observable")
    print(json.dumps({"event": "permissions-ready", "facts": facts, "sidecars": sidecar_paths}, separators=(",", ":")), flush=True)
    if not sys.stdin.readline():
        held.rollback()
        held.close()
        raise RuntimeError("permission probe coordinator did not release the held SQLite files")
    held.rollback()
    held.close()
    after_permissions = _assert_unchanged(baseline, "permission probes")
    result = {
        "initial_queries": initial_queries,
        "rebuild_acceptance": rebuild_acceptance,
        "media_acceptance": media_acceptance,
        "corruption": {"sha256": corrupt_digest, "removed_derived_paths": removed_corrupt,
                       "rebuild_published": recovered.published, "query_after_rebuild": recovered_query},
        "deletion": {"removed_derived_paths": removed_deleted, "rebuild_published": deleted_rebuild.published},
        "final_queries": final_queries,
        "permissions": facts,
        "archive": {
            "backup_usable_before": baseline["backup_validation"],
            "backup_usable_after": after_permissions["backup_validation"],
            "backup_validation_by_checkpoint": {
                "before_indexing": baseline["backup_validation"],
                "after_initial_indexing": after_initial["backup_validation"],
                "after_corruption_recovery": after_corruption["backup_validation"],
                "after_deletion_recovery": after_deletion["backup_validation"],
                "after_resume_scale_processor_acceptance": after_acceptance["backup_validation"],
                "after_permission_probes": after_permissions["backup_validation"],
            },
            "backup_bytes_and_metadata_unchanged": baseline["backup"] == after_permissions["backup"],
            "catalog_rows_unchanged": baseline["catalog"] == after_permissions["catalog"],
            "verified_checkpoints": ["before indexing", "after initial indexing", "after corruption recovery",
                                     "after deletion recovery", "after resume/scale/processor acceptance",
                                     "after permission probes"],
        },
    }
    print(json.dumps({"event": "scenario-result", "result": result}, separators=(",", ":")), flush=True)
    return 0


def _prepare_existing_snapshot() -> dict[str, object]:
    return {
        "backup": _backup_snapshot(),
        "catalog": _catalog_snapshot(),
        "backup_validation": _verify_fixture_backups(BACKUPS, _load_corpus()),
    }


def _assert_unchanged(expected: dict[str, object], step: str) -> dict[str, object]:
    actual = _prepare_existing_snapshot()
    if actual != expected:
        raise RuntimeError(f"synthetic archived bytes or metadata changed during {step}")
    return actual


def _probe(paths: list[str]) -> int:
    failures: dict[str, bool] = {}
    for raw in paths:
        path = Path(raw)
        if path == RUN:
            try:
                with os.scandir(path) as entries:
                    next(entries, None)
                failures["tmpfs_root_list"] = False
            except PermissionError:
                failures["tmpfs_root_list"] = True
            probe_path = path / ".uid10002-create-probe"
            try:
                descriptor = os.open(probe_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                os.close(descriptor)
                probe_path.unlink()
                failures["tmpfs_root_create"] = False
            except PermissionError:
                failures["tmpfs_root_create"] = True
            continue
        try:
            if path.is_dir():
                with os.scandir(path) as entries:
                    next(entries, None)
            else:
                descriptor = os.open(path, os.O_RDONLY)
                os.close(descriptor)
            failures[path.name] = False
        except PermissionError:
            failures[path.name] = True
        except FileNotFoundError:
            failures[path.name] = False
    print(json.dumps({"uid": os.geteuid(), "denied": failures}, separators=(",", ":")))
    return 0 if failures and all(failures.values()) else 1


def _supervise() -> int:
    if os.geteuid() != 0:
        raise RuntimeError("container fixture supervisor requires its configured root UID")
    for path in (RUN, ROOT, BACKUPS, INDEX_DIR):
        if not path.is_dir() or path.is_symlink():
            path.mkdir(parents=True, exist_ok=True)
    _prepare_fixtures()
    process = _run_as(OWNER_UID, [sys.executable, __file__, "--worker"],
                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        ready = _json_line(process)
        if ready.get("event") != "permissions-ready" or ready.get("facts", {}).get("uid") != OWNER_UID:
            raise RuntimeError("intended-user permission facts were not emitted")
        sidecars = list(ready["sidecars"])
        denied_paths = [str(RUN), str(INDEX_DIR), str(INDEX_PATH), *sidecars]
        denied = _run_as(DENIED_UID, [sys.executable, __file__, "--probe", *denied_paths],
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        stdout, stderr = denied.communicate(timeout=15)
        if denied.returncode != 0:
            raise RuntimeError(f"unprivileged access probe failed: {stderr.strip()} {stdout.strip()}")
        probe = json.loads(stdout)
        expected_denials = {"tmpfs_root_list", "tmpfs_root_create", INDEX_DIR.name, INDEX_PATH.name}
        expected_denials.update(Path(path).name for path in sidecars)
        denials = probe.get("denied", {})
        if (probe.get("uid") != DENIED_UID or set(denials) != expected_denials
                or not all(denials.values())):
            raise RuntimeError("distinct unprivileged user accessed the tmpfs root or an index path")
        if not process.stdin:
            raise RuntimeError("scenario child input was not available")
        process.stdin.write("release\n")
        process.stdin.flush()
        completed = _json_line(process)
        if completed.get("event") != "scenario-result" or process.wait(timeout=20) != 0:
            stderr_text = process.stderr.read() if process.stderr else ""
            raise RuntimeError(f"semantic scenario failed: {stderr_text.strip()}")
        result = completed["result"]
        result["permissions"]["denied_uid"] = probe["uid"]
        result["permissions"]["unprivileged_denied"] = probe["denied"]
        result["permissions"]["linux_mode_scope"] = "container Linux filesystem only"
        result["model"] = {
            "repository": "sentence-transformers/all-MiniLM-L6-v2",
            "revision": "8b3219a92973c328a8e22fadcfa821b5dc75636a",
            "model_sha256": hashlib.file_digest(MODEL_PATH.open("rb"), "sha256").hexdigest(),
            "adapter": "CPU ONNX Runtime with local tokenizer files",
            "inference_network": "none",
        }
        result["runtime"] = {"effective_uid": OWNER_UID, "documents": 12, "index_rebuilds": 3,
                             "backup_fixture": "synthetic", "catalog_fixture": "synthetic"}
        evidence_path = RUN / "evidence.json"
        evidence_path.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(json.dumps({"status": "passed", "evidence": result}, ensure_ascii=False, separators=(",", ":")))
        return 0
    finally:
        if process.poll() is None:
            if process.stdin:
                process.stdin.write("stop\n")
                process.stdin.flush()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)


if __name__ == "__main__":
    if "--probe" in sys.argv:
        raise SystemExit(_probe(sys.argv[sys.argv.index("--probe") + 1:]))
    if "--worker" in sys.argv:
        raise SystemExit(_worker())
    raise SystemExit(_supervise())
