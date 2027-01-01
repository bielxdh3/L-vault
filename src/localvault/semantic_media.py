"""Optional, local-only OCR and speech extraction for the semantic archive."""

from __future__ import annotations

from dataclasses import dataclass
from functools import lru_cache
import hashlib
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import tempfile
from typing import Callable, Iterator

from .semantic_archive import (
    ArchiveChunk,
    SemanticArchive,
    discard_corrupt_archive,
    is_corrupt_archive_error,
)
from .semantic_embeddings import LocalEmbeddingConfig, embed_text


_IMAGE_EXTENSIONS = {".bmp", ".jpeg", ".jpg", ".png", ".tif", ".tiff", ".webp"}
_TRANSCRIPTION_EXTENSIONS = {
    ".avi", ".flac", ".m4a", ".mkv", ".mov", ".mp3", ".mp4", ".mpeg", ".mpga",
    ".ogg", ".opus", ".wav", ".webm", ".wma",
}
_MAX_MEDIA_BYTES = 2 * 1024 * 1024 * 1024
_MAX_TEXT_BYTES = 400_000
_MAX_TEXT_CHARS = 100_000
_ENGINE_TIMEOUT_SECONDS = 60 * 60
_SHA256 = re.compile(r"^[a-fA-F0-9]{64}$")


@dataclass(frozen=True, slots=True)
class MediaSource:
    source_ref: str
    path: Path
    media_type: str
    mime_type: str = ""
    expected_sha256: str = ""


@dataclass(frozen=True, slots=True)
class MediaProcessingConfig:
    index_dir: Path | None = None
    semantic_enabled: bool = False
    embedding_executable: Path | None = None
    embedding_model: Path | None = None
    ocr_enabled: bool = False
    ocr_executable: Path | None = None
    transcription_enabled: bool = False
    transcription_executable: Path | None = None
    transcription_model: Path | None = None


@dataclass(frozen=True, slots=True)
class MediaProcessingResult:
    source_ref: str
    status: str
    reason: str = ""
    chunk: ArchiveChunk | None = None


@dataclass(frozen=True, slots=True)
class MediaIndexReport:
    results: tuple[MediaProcessingResult, ...]
    indexed_count: int
    published: bool


class _MediaProcessingIncomplete(Exception):
    pass


class _MediaCatalogUnreadable(Exception):
    pass


def _media_kind(source: MediaSource) -> str | None:
    suffix = Path(source.path).suffix.casefold()
    if suffix in _IMAGE_EXTENSIONS:
        return "ocr"
    if suffix in _TRANSCRIPTION_EXTENSIONS:
        return "transcription"
    return None


def _configured_file(value: Path | None) -> Path | None:
    if value is None:
        return None
    try:
        path = Path(value)
        if not path.is_absolute() or path.is_symlink() or not path.is_file():
            return None
        return path.resolve(strict=True)
    except (OSError, RuntimeError, TypeError, ValueError):
        return None


def _source_copy(source: MediaSource, vault_root: Path, destination: Path) -> tuple[str | None, str]:
    try:
        vault = (Path(vault_root).resolve(strict=True) / "vault").resolve(strict=True)
        path = Path(source.path)
        if path.is_symlink():
            return None, "source_not_regular"
        resolved = path.resolve(strict=True)
        if resolved != vault and vault not in resolved.parents:
            return None, "source_outside_vault"
        before = resolved.stat()
        if not resolved.is_file():
            return None, "source_not_regular"
        if before.st_size > _MAX_MEDIA_BYTES:
            return None, "source_too_large"
        digest = hashlib.sha256()
        copied = 0
        with resolved.open("rb") as source_file, destination.open("xb") as output:
            opened = os.fstat(source_file.fileno())
            if (opened.st_dev, opened.st_ino) != (before.st_dev, before.st_ino):
                return None, "source_changed"
            while True:
                block = source_file.read(1024 * 1024)
                if not block:
                    break
                copied += len(block)
                if copied > _MAX_MEDIA_BYTES:
                    return None, "source_too_large"
                digest.update(block)
                output.write(block)
        after = resolved.stat()
        if (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns) != (
            before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns
        ):
            return None, "source_changed"
        actual = digest.hexdigest()
        if source.expected_sha256:
            if not _SHA256.fullmatch(source.expected_sha256) or actual.casefold() != source.expected_sha256.casefold():
                return None, "catalog_hash_mismatch"
        return actual, ""
    except FileNotFoundError:
        return None, "source_missing"
    except (OSError, RuntimeError, ValueError):
        return None, "source_unavailable"


def _read_output(path: Path) -> str | None:
    try:
        with path.open("rb") as handle:
            value = handle.read(_MAX_TEXT_BYTES + 1)
        if len(value) > _MAX_TEXT_BYTES:
            return None
        text = value.decode("utf-8").strip()
        return text if len(text) <= _MAX_TEXT_CHARS else None
    except (OSError, UnicodeError):
        return None


@lru_cache(maxsize=8)
def _sha256_file(path: Path) -> str | None:
    try:
        with path.open("rb") as handle:
            return hashlib.file_digest(handle, "sha256").hexdigest()
    except OSError:
        return None


def process_media(
    source: MediaSource,
    *,
    vault_root: Path,
    config: MediaProcessingConfig,
    temporary_root: Path | None = None,
    runner: Callable = subprocess.run,
) -> MediaProcessingResult:
    """Extract text from one supported source without giving an engine the original path."""
    kind = _media_kind(source)
    if kind is None:
        return MediaProcessingResult(source.source_ref, "unsupported", "unsupported_media_type")
    enabled = config.ocr_enabled is True if kind == "ocr" else config.transcription_enabled is True
    if not enabled:
        return MediaProcessingResult(source.source_ref, "disabled", f"{kind}_disabled")

    executable = _configured_file(config.ocr_executable if kind == "ocr" else config.transcription_executable)
    if executable is None:
        reason = "ocr_engine_not_configured" if kind == "ocr" else "transcription_engine_not_configured"
        return MediaProcessingResult(source.source_ref, "unavailable", reason)
    engine_sha256 = _sha256_file(executable)
    if engine_sha256 is None:
        return MediaProcessingResult(source.source_ref, "unavailable", "media_engine_unavailable")
    model = None
    model_sha256 = None
    if kind == "transcription":
        model = _configured_file(config.transcription_model)
        if model is None:
            return MediaProcessingResult(source.source_ref, "unavailable", "transcription_model_not_configured")
        model_sha256 = _sha256_file(model)
        if model_sha256 is None:
            return MediaProcessingResult(source.source_ref, "unavailable", "transcription_model_unavailable")
    if temporary_root is None or not Path(temporary_root).is_dir():
        return MediaProcessingResult(source.source_ref, "unavailable", "private_temp_directory_unavailable")

    with tempfile.TemporaryDirectory(prefix="lv-semantic-", dir=temporary_root) as temporary:
        work = Path(temporary)
        try:
            work.chmod(0o700)
        except OSError:
            pass
        suffix = Path(source.path).suffix.casefold()
        copied_input = work / f"media{suffix}"
        source_sha256, copy_error = _source_copy(source, vault_root, copied_input)
        if copy_error:
            return MediaProcessingResult(source.source_ref, "stale_source" if copy_error in {"source_changed", "catalog_hash_mismatch"} else "unavailable", copy_error)

        if kind == "ocr":
            output = work / "media.txt"
            arguments = [str(executable), str(copied_input), "stdout"]
            try:
                with output.open("wb") as stdout:
                    completed = runner(
                        arguments, stdin=subprocess.DEVNULL, stdout=stdout, stderr=subprocess.DEVNULL,
                        cwd=work, timeout=_ENGINE_TIMEOUT_SECONDS, check=False, shell=False,
                    )
            except subprocess.TimeoutExpired:
                return MediaProcessingResult(source.source_ref, "failed", "ocr_timeout")
            except OSError:
                return MediaProcessingResult(source.source_ref, "unavailable", "ocr_engine_unavailable")
            if completed.returncode != 0:
                return MediaProcessingResult(source.source_ref, "failed", "ocr_engine_failed")
            text = _read_output(output)
            engine = "tesseract"
        else:
            output_dir = work / "output"
            output_dir.mkdir(mode=0o700)
            output = output_dir / "media.txt"
            arguments = [
                str(executable), str(copied_input), "--model", str(model),
                "--output_format", "txt", "--output_dir", str(output_dir),
            ]
            try:
                completed = runner(
                    arguments, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                    cwd=work, timeout=_ENGINE_TIMEOUT_SECONDS, check=False, shell=False,
                )
            except subprocess.TimeoutExpired:
                return MediaProcessingResult(source.source_ref, "failed", "transcription_timeout")
            except OSError:
                return MediaProcessingResult(source.source_ref, "unavailable", "transcription_engine_unavailable")
            if completed.returncode != 0:
                return MediaProcessingResult(source.source_ref, "failed", "transcription_engine_failed")
            text = _read_output(output)
            engine = "whisper"

        if text is None:
            return MediaProcessingResult(source.source_ref, "failed", "text_output_missing_invalid_or_oversized")
        if not text:
            return MediaProcessingResult(source.source_ref, "empty", "no_text_detected")
        metadata: dict[str, object] = {
            "media_type": str(source.media_type)[:512] or "media",
            "processing": kind,
            "engine": engine,
            "engine_sha256": engine_sha256,
            "source_sha256": source_sha256,
        }
        if source.mime_type:
            metadata["mime_type"] = source.mime_type[:512]
        if model_sha256:
            metadata["model_sha256"] = model_sha256
        embedding = None
        if config.semantic_enabled is True:
            result = embed_text(
                text,
                config=LocalEmbeddingConfig(
                    True,
                    config.embedding_executable,
                    config.embedding_model,
                    Path(temporary_root),
                ),
            )
            if result.status != "embedded" or result.embedding is None:
                return MediaProcessingResult(source.source_ref, result.status, result.reason)
            embedding = result.embedding
            metadata.update(result.metadata or {})
        chunk_id = "ocr" if kind == "ocr" else "transcription"
        chunk = ArchiveChunk(source.source_ref, chunk_id, text, metadata, embedding)
        return MediaProcessingResult(source.source_ref, "indexed", chunk=chunk)


def _catalog_sources(catalog_path: Path) -> Iterator[MediaSource]:
    if not catalog_path.is_file():
        return
    connection = sqlite3.connect(f"{catalog_path.resolve().as_uri()}?mode=ro", uri=True)
    connection.row_factory = sqlite3.Row
    try:
        for row in connection.execute(
            "SELECT id, path, media_type, mime_type, sha256 FROM photo_items "
            "WHERE path IS NOT NULL AND path != '' ORDER BY id"
        ):
            path = Path(row["path"])
            yield MediaSource(f"photos://{row['id']}", path if path.is_absolute() else catalog_path.parent.parent / path, row["media_type"] or "photo", row["mime_type"] or "", row["sha256"] or "")
        for row in connection.execute(
            "SELECT id, path, mime_type, sha256 FROM gmail_attachments "
            "WHERE path IS NOT NULL AND path != '' ORDER BY id"
        ):
            path = Path(row["path"])
            yield MediaSource(f"attachments://{row['id']}", path if path.is_absolute() else catalog_path.parent.parent / path, "attachment", row["mime_type"] or "", row["sha256"] or "")
    finally:
        connection.close()


def semantic_index_path(index_dir: Path | str | None, root: Path, kind: str) -> Path:
    base = Path(index_dir) if index_dir is not None else Path(root) / "index" / "semantic"
    if base.is_symlink():
        raise PermissionError("semantic index directory must not be a link")
    if not base.is_absolute():
        base = Path(root) / base
    resolved_root = Path(root).resolve()
    directory = base.resolve()
    if resolved_root != directory and resolved_root not in directory.parents:
        raise ValueError("semantic index directory must be inside the LocalVault root")
    vault_dir = (resolved_root / "vault").resolve()
    if directory == vault_dir or vault_dir in directory.parents:
        raise ValueError("semantic index directory must be outside source archives")
    if directory.exists():
        if directory.is_symlink() or not directory.is_dir():
            raise PermissionError("semantic index directory is not a private directory")
    elif os.name == "nt":
        raise PermissionError("semantic index directory must be created with private Windows permissions")
    else:
        directory.mkdir(mode=0o700, parents=True)
        directory.chmod(0o700)
    return directory / f"{kind}.sqlite"


def _index_path(config: MediaProcessingConfig, root: Path, kind: str) -> Path:
    return semantic_index_path(config.index_dir, root, kind)


def rebuild_media_index(
    root: Path,
    *,
    config: MediaProcessingConfig,
    runner: Callable = subprocess.run,
) -> MediaIndexReport:
    """Rebuild enabled processors independently; disabled processors retain their cache."""
    if config.ocr_enabled is not True and config.transcription_enabled is not True:
        return MediaIndexReport((), 0, False)

    catalog_path = Path(root) / "db" / "localvault.sqlite"
    if not catalog_path.is_file():
        result = MediaProcessingResult("catalog", "unavailable", "source_catalog_missing")
        return MediaIndexReport((result,), 0, False)
    results: list[MediaProcessingResult] = []
    indexed_count = 0
    published = False
    for kind, enabled in (("ocr", config.ocr_enabled is True), ("transcription", config.transcription_enabled is True)):
        if not enabled:
            continue
        try:
            index_path = _index_path(config, root, kind)
        except (OSError, ValueError, TypeError):
            results.append(MediaProcessingResult(f"{kind}_index", "unavailable", "private_index_storage_unavailable"))
            continue
        try:
            archive = SemanticArchive(index_path)
        except (sqlite3.Error, ValueError) as exc:
            if not is_corrupt_archive_error(exc):
                results.append(MediaProcessingResult(f"{kind}_index", "unavailable", "private_index_storage_unavailable"))
                continue
            try:
                discard_corrupt_archive(index_path)
                archive = SemanticArchive(index_path)
            except (OSError, ValueError, TypeError, sqlite3.Error):
                results.append(MediaProcessingResult(f"{kind}_index", "unavailable", "private_index_storage_unavailable"))
                continue
        except (OSError, TypeError):
            results.append(MediaProcessingResult(f"{kind}_index", "unavailable", "private_index_storage_unavailable"))
            continue
        indexed_for_kind = 0

        def chunks():
            nonlocal indexed_for_kind
            try:
                for source in _catalog_sources(catalog_path):
                    source_kind = _media_kind(source)
                    if source_kind not in {kind, None}:
                        continue
                    result = process_media(source, vault_root=root, config=config, temporary_root=index_path.parent, runner=runner)
                    results.append(result)
                    if result.status in {"failed", "unavailable", "stale_source"}:
                        raise _MediaProcessingIncomplete
                    if result.chunk is not None:
                        indexed_for_kind += 1
                        yield result.chunk
            except sqlite3.Error as exc:
                raise _MediaCatalogUnreadable from exc

        for attempt in (0, 1):
            attempt_start = len(results)
            indexed_for_kind = 0
            try:
                archive.rebuild(chunks())
            except _MediaCatalogUnreadable:
                del results[attempt_start:]
                indexed_for_kind = 0
                results.append(MediaProcessingResult("catalog", "unavailable", "source_catalog_unreadable"))
                return MediaIndexReport(tuple(results), indexed_count, published)
            except _MediaProcessingIncomplete:
                break
            except sqlite3.DatabaseError as exc:
                if isinstance(exc, sqlite3.OperationalError) or attempt:
                    results.append(MediaProcessingResult(f"{kind}_index", "failed", "index_rebuild_failed"))
                    break
                del results[attempt_start:]
                indexed_for_kind = 0
                try:
                    discard_corrupt_archive(index_path)
                    archive = SemanticArchive(index_path)
                except (OSError, ValueError, TypeError, sqlite3.Error):
                    results.append(MediaProcessingResult(f"{kind}_index", "unavailable", "private_index_storage_unavailable"))
                    break
            except (OSError, ValueError, sqlite3.Error):
                results.append(MediaProcessingResult(f"{kind}_index", "failed", "index_rebuild_failed"))
                break
            else:
                published = True
                indexed_count += indexed_for_kind
                break
    return MediaIndexReport(tuple(results), indexed_count, published)
