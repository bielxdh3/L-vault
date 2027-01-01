import hashlib
import os
import sqlite3
import subprocess
from pathlib import Path

import pytest

from localvault.config import default_config


def _make_windows_private(path: Path) -> None:
    from localvault.semantic_archive import _query_windows_acl_facts

    facts, = _query_windows_acl_facts([path])
    caller = str(facts["caller_sid"])
    owner = str(facts["expected_owner_sid"])
    icacls = Path(os.environ["SystemRoot"]) / "System32" / "icacls.exe"
    result = subprocess.run([str(icacls), str(path), "/reset"], capture_output=True, check=False)
    if result.returncode:
        raise RuntimeError("could not prepare disposable private test directory")
    result = subprocess.run([str(icacls), str(path), "/setowner", f"*{owner}"], capture_output=True, check=False)
    if result.returncode:
        raise RuntimeError("could not set disposable private test directory owner")
    result = subprocess.run(
        [str(icacls), str(path), "/inheritance:r", "/grant:r", f"*{caller}:(OI)(CI)F", "*S-1-5-18:(OI)(CI)F", "*S-1-5-32-544:(OI)(CI)F"],
        capture_output=True,
        check=False,
    )
    if result.returncode:
        raise RuntimeError("could not grant disposable private test directory access")


@pytest.fixture(autouse=True)
def _private_test_directory(tmp_path):
    if os.name == "nt":
        _make_windows_private(tmp_path)
    else:
        tmp_path.chmod(0o700)


def _module():
    try:
        from localvault import semantic_media
    except ImportError as exc:
        pytest.fail(f"local semantic media processing is missing: {exc}")
    return semantic_media


def _source(tmp_path: Path, name: str, payload: bytes):
    root = tmp_path / "vault-root"
    source_path = root / "vault" / name
    source_path.parent.mkdir(parents=True)
    source_path.write_bytes(payload)
    return root, source_path


def _private_index_dir(root: Path) -> Path:
    path = root / "index" / "semantic"
    path.mkdir(mode=0o700, parents=True)
    if os.name == "nt":
        _make_windows_private(path)
    else:
        path.chmod(0o700)
    return path


def _executable(tmp_path: Path, name: str) -> Path:
    path = tmp_path / name
    path.write_bytes(b"synthetic executable marker")
    return path


def test_semantic_media_engines_are_disabled_by_default(tmp_path):
    options = default_config(tmp_path)["semantic_archive"]

    assert options["text_index_enabled"] is False
    assert options["semantic_enabled"] is False
    assert options["embedding_executable"] == ""
    assert options["embedding_model"] == ""
    assert options["ocr_enabled"] is False
    assert options["transcription_enabled"] is False


def test_ocr_uses_only_local_copy_and_preserves_source(tmp_path):
    semantic_media = _module()
    payload = b"synthetic image bytes"
    root, source_path = _source(tmp_path, "photos/photo.png", payload)
    original_stat = source_path.stat()
    source_digest = hashlib.sha256(payload).hexdigest()
    executable = _executable(tmp_path, "tesseract.exe")
    source = semantic_media.MediaSource("photos://17", source_path, "photo", "image/png", source_digest)
    config = semantic_media.MediaProcessingConfig(index_dir=_private_index_dir(root), ocr_enabled=True, ocr_executable=executable)
    observed = []

    def local_runner(arguments, **kwargs):
        copied_input = Path(arguments[1])
        assert copied_input != source_path
        assert copied_input.read_bytes() == payload
        assert arguments[0] == str(executable)
        assert arguments[2] == "stdout"
        assert kwargs["shell"] is False
        assert kwargs["stderr"] is subprocess.DEVNULL
        observed.append(copied_input)
        kwargs["stdout"].write(b"A synthetic sign points north.")
        return subprocess.CompletedProcess(arguments, 0)

    result = semantic_media.process_media(
        source, vault_root=root, config=config, temporary_root=config.index_dir, runner=local_runner
    )

    assert result.status == "indexed"
    assert result.reason == ""
    assert result.chunk.source_ref == "photos://17"
    assert result.chunk.chunk_id == "ocr"
    assert result.chunk.text == "A synthetic sign points north."
    assert result.chunk.metadata == {
        "media_type": "photo",
        "processing": "ocr",
        "engine": "tesseract",
        "engine_sha256": hashlib.sha256(executable.read_bytes()).hexdigest(),
        "source_sha256": source_digest,
        "mime_type": "image/png",
    }
    assert len(observed) == 1
    assert not observed[0].exists()
    assert source_path.read_bytes() == payload
    assert source_path.stat().st_mtime_ns == original_stat.st_mtime_ns


def test_transcription_requires_and_uses_an_explicit_local_model(tmp_path):
    semantic_media = _module()
    payload = b"synthetic audio bytes"
    root, source_path = _source(tmp_path, "audio/meeting.wav", payload)
    executable = _executable(tmp_path, "whisper.exe")
    model = tmp_path / "small.pt"
    model.write_bytes(b"synthetic local model")
    source = semantic_media.MediaSource("attachment://8", source_path, "audio", "audio/wav")
    config = semantic_media.MediaProcessingConfig(
        index_dir=_private_index_dir(root),
        transcription_enabled=True,
        transcription_executable=executable,
        transcription_model=model,
    )
    observed = []

    def local_runner(arguments, **kwargs):
        copied_input = Path(arguments[1])
        assert copied_input != source_path
        assert copied_input.read_bytes() == payload
        assert arguments[arguments.index("--model") + 1] == str(model.resolve())
        assert arguments[arguments.index("--output_format") + 1] == "txt"
        assert kwargs["shell"] is False
        assert kwargs["stderr"] is subprocess.DEVNULL
        output_dir = Path(arguments[arguments.index("--output_dir") + 1])
        (output_dir / "media.txt").write_text("A synthetic meeting about backups.", encoding="utf-8")
        observed.append((copied_input, output_dir))
        return subprocess.CompletedProcess(arguments, 0)

    result = semantic_media.process_media(
        source, vault_root=root, config=config, temporary_root=config.index_dir, runner=local_runner
    )

    assert result.status == "indexed"
    assert result.chunk.chunk_id == "transcription"
    assert result.chunk.text == "A synthetic meeting about backups."
    assert result.chunk.metadata["processing"] == "transcription"
    assert result.chunk.metadata["engine"] == "whisper"
    assert result.chunk.metadata["model_sha256"] == hashlib.sha256(model.read_bytes()).hexdigest()
    assert not observed[0][0].exists()
    assert not observed[0][1].exists()
    assert source_path.read_bytes() == payload


def test_semantic_media_uses_configured_local_embedding_model(tmp_path, monkeypatch):
    semantic_media = _module()
    payload = b"synthetic image bytes"
    root, source_path = _source(tmp_path, "photos/photo.png", payload)
    executable = _executable(tmp_path, "tesseract.exe")
    embedder = _executable(tmp_path, "embedding-adapter.exe")
    model = _executable(tmp_path, "embedding-model.bin")
    config = semantic_media.MediaProcessingConfig(
        index_dir=_private_index_dir(root),
        semantic_enabled=True,
        embedding_executable=embedder,
        embedding_model=model,
        ocr_enabled=True,
        ocr_executable=executable,
    )
    source = semantic_media.MediaSource("photos://17", source_path, "photo", "image/png")
    seen = []

    class FakeEmbedder:
        def __init__(self, stdout):
            self.returncode = 0
            self.stdout = stdout

        def communicate(self, input, timeout):
            assert input == b'{"schema":1,"text":"A synthetic sign."}'
            seen.append(timeout)
            self.stdout.write(b'{"schema":1,"embedding":[0.8,0.2]}')

        def poll(self):
            return self.returncode

        def kill(self):
            self.returncode = -9

    monkeypatch.setattr(subprocess, "Popen", lambda arguments, **kwargs: FakeEmbedder(kwargs["stdout"]))

    def local_runner(arguments, **kwargs):
        kwargs["stdout"].write(b"A synthetic sign.")
        return subprocess.CompletedProcess(arguments, 0)

    result = semantic_media.process_media(
        source, vault_root=root, config=config, temporary_root=config.index_dir, runner=local_runner
    )

    assert result.status == "indexed"
    assert result.chunk.embedding == (0.8, 0.2)
    assert result.chunk.metadata["embedding_model_sha256"] == hashlib.sha256(model.read_bytes()).hexdigest()
    assert result.chunk.metadata["embedding_executable_sha256"] == hashlib.sha256(embedder.read_bytes()).hexdigest()
    assert seen and seen[0] <= 120


def test_disabled_processing_never_launches_an_engine(tmp_path):
    semantic_media = _module()
    root, source_path = _source(tmp_path, "photos/photo.png", b"synthetic image")
    source = semantic_media.MediaSource("photos://1", source_path, "photo", "image/png")

    def unexpected_runner(*args, **kwargs):
        pytest.fail("disabled processing launched an engine")

    result = semantic_media.process_media(
        source,
        vault_root=root,
        config=semantic_media.MediaProcessingConfig(),
        runner=unexpected_runner,
    )

    assert result.status == "disabled"
    assert result.reason == "ocr_disabled"
    assert result.chunk is None


def test_enabled_processor_reports_unavailable_engine_without_inventing_text(tmp_path):
    semantic_media = _module()
    root, source_path = _source(tmp_path, "photos/photo.jpg", b"synthetic image")
    source = semantic_media.MediaSource("photos://2", source_path, "photo", "image/jpeg")

    def unexpected_runner(*args, **kwargs):
        pytest.fail("an unconfigured engine was launched")

    result = semantic_media.process_media(
        source,
        vault_root=root,
        config=semantic_media.MediaProcessingConfig(ocr_enabled=True),
        runner=unexpected_runner,
    )

    assert result.status == "unavailable"
    assert result.reason == "ocr_engine_not_configured"
    assert result.chunk is None


def test_unsupported_input_is_reported_without_launching_an_engine(tmp_path):
    semantic_media = _module()
    root, source_path = _source(tmp_path, "docs/scan.pdf", b"synthetic PDF")
    source = semantic_media.MediaSource("file://3", source_path, "document", "application/pdf")

    def unexpected_runner(*args, **kwargs):
        pytest.fail("unsupported input launched an engine")

    result = semantic_media.process_media(
        source,
        vault_root=root,
        config=semantic_media.MediaProcessingConfig(ocr_enabled=True, transcription_enabled=True),
        runner=unexpected_runner,
    )

    assert result.status == "unsupported"
    assert result.reason == "unsupported_media_type"
    assert result.chunk is None


def test_stale_source_hash_is_not_indexed(tmp_path):
    semantic_media = _module()
    payload = b"synthetic source changed after cataloging"
    root, source_path = _source(tmp_path, "photos/photo.png", payload)
    source = semantic_media.MediaSource("photos://9", source_path, "photo", "image/png", "0" * 64)
    config = semantic_media.MediaProcessingConfig(
        index_dir=_private_index_dir(root),
        ocr_enabled=True,
        ocr_executable=_executable(tmp_path, "tesseract.exe"),
    )

    result = semantic_media.process_media(
        source,
        vault_root=root,
        config=config,
        temporary_root=config.index_dir,
        runner=lambda *args, **kwargs: pytest.fail("stale source was passed to the engine"),
    )

    assert result.status == "stale_source"
    assert result.chunk is None


def test_rebuild_media_index_reads_catalog_and_indexes_synthetic_media(tmp_path):
    semantic_media = _module()
    root, photo_path = _source(tmp_path, "photos/sign.png", b"synthetic image bytes")
    audio_path = root / "vault" / "gmail" / "attachments" / "clip.wav"
    audio_path.parent.mkdir(parents=True)
    audio_path.write_bytes(b"synthetic audio bytes")
    catalog = root / "db" / "localvault.sqlite"
    catalog.parent.mkdir(parents=True)
    with sqlite3.connect(catalog) as connection:
        connection.executescript(
            "CREATE TABLE photo_items (id INTEGER, path TEXT, media_type TEXT, mime_type TEXT, sha256 TEXT);"
            "CREATE TABLE gmail_attachments (id INTEGER, path TEXT, mime_type TEXT, sha256 TEXT);"
        )
        connection.execute(
            "INSERT INTO photo_items VALUES (1, ?, 'photo', 'image/png', ?)",
            (str(photo_path), hashlib.sha256(photo_path.read_bytes()).hexdigest()),
        )
        connection.execute(
            "INSERT INTO gmail_attachments VALUES (2, ?, 'audio/wav', ?)",
            (str(audio_path), hashlib.sha256(audio_path.read_bytes()).hexdigest()),
        )
    catalog_before = catalog.read_bytes()
    config = semantic_media.MediaProcessingConfig(
        index_dir=_private_index_dir(root),
        ocr_enabled=True,
        transcription_enabled=True,
        ocr_executable=_executable(tmp_path, "tesseract.exe"),
        transcription_executable=_executable(tmp_path, "whisper.exe"),
        transcription_model=_executable(tmp_path, "model.pt"),
    )

    def local_runner(arguments, **kwargs):
        if arguments[0].endswith("tesseract.exe"):
            kwargs["stdout"].write(b"synthetic sign")
        else:
            output_dir = Path(arguments[arguments.index("--output_dir") + 1])
            (output_dir / "media.txt").write_text("synthetic voice", encoding="utf-8")
        assert kwargs["shell"] is False
        return subprocess.CompletedProcess(arguments, 0)

    report = semantic_media.rebuild_media_index(root, config=config, runner=local_runner)

    assert report.published is True
    assert report.indexed_count == 2
    assert {item.status for item in report.results} == {"indexed"}
    from localvault.semantic_archive import SemanticArchive

    indexed_ocr = SemanticArchive(config.index_dir / "ocr.sqlite")
    indexed_transcription = SemanticArchive(config.index_dir / "transcription.sqlite")
    assert indexed_ocr.search("sign")[0].source_ref == "photos://1"
    assert indexed_transcription.search("voice")[0].source_ref == "attachments://2"
    assert catalog.read_bytes() == catalog_before
    assert photo_path.read_bytes() == b"synthetic image bytes"
    assert audio_path.read_bytes() == b"synthetic audio bytes"


def test_rebuild_media_index_recovers_from_a_corrupt_media_archive(tmp_path):
    semantic_media = _module()
    from localvault.semantic_archive import SemanticArchive

    root, photo_path = _source(tmp_path, "photos/sign.png", b"synthetic image bytes")
    catalog = root / "db" / "localvault.sqlite"
    catalog.parent.mkdir(parents=True)
    with sqlite3.connect(catalog) as connection:
        connection.executescript(
            "CREATE TABLE photo_items (id INTEGER, path TEXT, media_type TEXT, mime_type TEXT, sha256 TEXT);"
            "CREATE TABLE gmail_attachments (id INTEGER, path TEXT, mime_type TEXT, sha256 TEXT);"
        )
        connection.execute(
            "INSERT INTO photo_items VALUES (1, ?, 'photo', 'image/png', ?)",
            (str(photo_path), hashlib.sha256(photo_path.read_bytes()).hexdigest()),
        )
    index_dir = _private_index_dir(root)
    index_path = index_dir / "ocr.sqlite"
    index_path.write_bytes(b"not a sqlite index")
    config = semantic_media.MediaProcessingConfig(
        index_dir=index_dir,
        ocr_enabled=True,
        ocr_executable=_executable(tmp_path, "tesseract.exe"),
    )

    def local_runner(arguments, **kwargs):
        kwargs["stdout"].write(b"Recovered sign")
        return subprocess.CompletedProcess(arguments, 0)

    report = semantic_media.rebuild_media_index(root, config=config, runner=local_runner)

    assert report.published is True
    assert report.indexed_count == 1
    assert SemanticArchive(index_path).search("recovered")[0].source_ref == "photos://1"


def test_rebuild_media_index_recovers_from_damaged_media_archive_pages(tmp_path):
    semantic_media = _module()
    from localvault.semantic_archive import ArchiveChunk, SemanticArchive

    root, photo_path = _source(tmp_path, "photos/sign.png", b"synthetic image bytes")
    catalog = root / "db" / "localvault.sqlite"
    catalog.parent.mkdir(parents=True)
    with sqlite3.connect(catalog) as connection:
        connection.executescript(
            "CREATE TABLE photo_items (id INTEGER, path TEXT, media_type TEXT, mime_type TEXT, sha256 TEXT);"
            "CREATE TABLE gmail_attachments (id INTEGER, path TEXT, mime_type TEXT, sha256 TEXT);"
        )
        connection.execute(
            "INSERT INTO photo_items VALUES (1, ?, 'photo', 'image/png', ?)",
            (str(photo_path), hashlib.sha256(photo_path.read_bytes()).hexdigest()),
        )
    index_dir = _private_index_dir(root)
    index_path = index_dir / "ocr.sqlite"
    archive = SemanticArchive(index_path)
    archive.rebuild(
        ArchiveChunk(f"photos://seed-{index}", "ocr", "synthetic damaged page text " * 20)
        for index in range(2000)
    )
    payload = bytearray(index_path.read_bytes())
    assert len(payload) > 16_384
    payload[-8192:] = b"\x00" * 8192
    index_path.write_bytes(payload)
    config = semantic_media.MediaProcessingConfig(
        index_dir=index_dir,
        ocr_enabled=True,
        ocr_executable=_executable(tmp_path, "tesseract.exe"),
    )

    def local_runner(arguments, **kwargs):
        kwargs["stdout"].write(b"Recovered sign")
        return subprocess.CompletedProcess(arguments, 0)

    report = semantic_media.rebuild_media_index(root, config=config, runner=local_runner)

    assert report.published is True
    assert report.indexed_count == 1
    assert SemanticArchive(index_path).search("recovered")[0].source_ref == "photos://1"


def test_media_catalog_damage_keeps_a_healthy_search_index(tmp_path):
    semantic_media = _module()
    from localvault.semantic_archive import SemanticArchive
    from localvault.semantic_catalog import search_semantic_indexes

    root, photo_path = _source(tmp_path, "photos/sign.png", b"synthetic image bytes")
    catalog = root / "db" / "localvault.sqlite"
    catalog.parent.mkdir(parents=True)
    with sqlite3.connect(catalog) as connection:
        connection.executescript(
            "CREATE TABLE photo_items (id INTEGER, path TEXT, media_type TEXT, mime_type TEXT, sha256 TEXT);"
            "CREATE TABLE gmail_attachments (id INTEGER, path TEXT, mime_type TEXT, sha256 TEXT);"
        )
        connection.execute(
            "INSERT INTO photo_items VALUES (1, ?, 'photo', 'image/png', ?)",
            (str(photo_path), hashlib.sha256(photo_path.read_bytes()).hexdigest()),
        )
    index_dir = _private_index_dir(root)
    config = semantic_media.MediaProcessingConfig(
        index_dir=index_dir,
        ocr_enabled=True,
        ocr_executable=_executable(tmp_path, "tesseract.exe"),
    )

    def local_runner(arguments, **kwargs):
        kwargs["stdout"].write(b"Preserved sign")
        return subprocess.CompletedProcess(arguments, 0)

    initial = semantic_media.rebuild_media_index(root, config=config, runner=local_runner)
    assert initial.published is True
    payload = bytearray(catalog.read_bytes())
    assert len(payload) > 4096
    payload[-4096:] = b"\x00" * 4096
    catalog.write_bytes(payload)

    report = semantic_media.rebuild_media_index(root, config=config, runner=local_runner)
    found = search_semantic_indexes(
        root,
        "preserved",
        options=default_config(root)["semantic_archive"] | {"ocr_enabled": True, "index_dir": str(index_dir)},
    )

    assert report.published is False
    assert report.indexed_count == 0
    assert report.results == (
        semantic_media.MediaProcessingResult("catalog", "unavailable", "source_catalog_unreadable"),
    )
    assert found.index_status == "ready"
    assert found.results[0].source_ref == "photos://1"
    assert SemanticArchive(index_dir / "ocr.sqlite").search("preserved")[0].source_ref == "photos://1"


def test_default_media_rebuild_does_not_create_or_clear_the_index(tmp_path):
    semantic_media = _module()
    from localvault.semantic_archive import ArchiveChunk, SemanticArchive

    root, _ = _source(tmp_path, "photos/photo.png", b"synthetic image")
    index_path = _private_index_dir(root) / "ocr.sqlite"
    archive = SemanticArchive(index_path)
    archive.upsert(ArchiveChunk("photos://existing", "ocr", "preserve existing derived text"))

    report = semantic_media.rebuild_media_index(root, config=semantic_media.MediaProcessingConfig())

    assert report.published is False
    assert report.indexed_count == 0
    assert [item.source_ref for item in archive.search("preserve existing")] == ["photos://existing"]
