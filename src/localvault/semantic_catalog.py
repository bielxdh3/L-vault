"""Local catalog text indexing and hybrid search over rebuildable caches."""

from __future__ import annotations

from dataclasses import dataclass
from email import policy
from email.parser import BytesParser
import hashlib
from html.parser import HTMLParser
import os
from pathlib import Path
import sqlite3
import stat
from typing import Iterator

from .semantic_archive import (
    ArchiveChunk,
    SearchResult,
    SemanticArchive,
    discard_corrupt_archive,
    is_corrupt_archive_error,
)
from .semantic_embeddings import LocalEmbeddingConfig, embed_text
from .semantic_media import semantic_index_path


_SUPPORTED_TEXT_EXTENSIONS = {
    ".csv", ".htm", ".html", ".ini", ".json", ".log", ".md", ".rst", ".text", ".toml",
    ".txt", ".xml", ".yaml", ".yml",
}
_MAX_SOURCE_BYTES = 4 * 1024 * 1024
_MAX_GMAIL_TEXT_CHARS = 4 * 1024 * 1024
_MAX_CHUNK_CHARS = 8_000
_CHUNK_OVERLAP = 256


@dataclass(frozen=True, slots=True)
class CatalogProcessingResult:
    source_ref: str
    status: str
    reason: str = ""


@dataclass(frozen=True, slots=True)
class CatalogIndexReport:
    results: tuple[CatalogProcessingResult, ...]
    indexed_count: int
    published: bool


@dataclass(frozen=True, slots=True)
class SemanticSearchReport:
    results: tuple[SearchResult, ...]
    embedding_status: str
    fallback_reason: str = ""
    warnings: tuple[str, ...] = ()
    # "ready" when an index file exists and could be searched; "unavailable"
    # when index files exist but none could be read; otherwise "missing" when a
    # content processor is enabled, or "disabled" when nothing is configured.
    index_status: str = "ready"


@dataclass(frozen=True, slots=True)
class _CatalogText:
    source_ref: str
    text: str
    metadata: dict[str, object]


class _VisibleText(HTMLParser):
    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self._hidden = 0
        self.parts: list[str] = []

    def handle_starttag(self, tag: str, attrs) -> None:
        if tag.casefold() in {"script", "style"}:
            self._hidden += 1

    def handle_endtag(self, tag: str) -> None:
        if tag.casefold() in {"script", "style"} and self._hidden:
            self._hidden -= 1

    def handle_data(self, data: str) -> None:
        if not self._hidden:
            self.parts.append(data)


def _read_vault_file(root: Path, value: str, expected_sha256: str | None) -> tuple[bytes | None, str, str]:
    try:
        vault_root = (Path(root).resolve(strict=True) / "vault").resolve(strict=True)
        path = Path(value)
        if path.is_symlink():
            return None, "unavailable", "source_not_regular"
        resolved = path.resolve(strict=True)
        if resolved != vault_root and vault_root not in resolved.parents:
            return None, "unavailable", "source_outside_vault"
        before = resolved.stat()
        if not stat.S_ISREG(before.st_mode):
            return None, "unavailable", "source_not_regular"
        if before.st_size > _MAX_SOURCE_BYTES:
            return None, "failed", "text_source_too_large"
        digest = hashlib.sha256()
        payload = bytearray()
        with resolved.open("rb") as source:
            opened = os.fstat(source.fileno())
            if (opened.st_dev, opened.st_ino) != (before.st_dev, before.st_ino):
                return None, "stale_source", "source_changed"
            while True:
                block = source.read(min(64 * 1024, _MAX_SOURCE_BYTES + 1 - len(payload)))
                if not block:
                    break
                payload.extend(block)
                digest.update(block)
                if len(payload) > _MAX_SOURCE_BYTES:
                    return None, "failed", "text_source_too_large"
        after = resolved.stat()
        if (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns) != (
            before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns
        ):
            return None, "stale_source", "source_changed"
        actual = digest.hexdigest()
        if expected_sha256 and actual.casefold() != expected_sha256.casefold():
            return None, "stale_source", "catalog_hash_mismatch"
        return bytes(payload), "indexed", actual
    except FileNotFoundError:
        return None, "unavailable", "source_missing"
    except (OSError, RuntimeError, ValueError):
        return None, "unavailable", "source_unavailable"


def _decode_text(payload: bytes, suffix: str) -> str | None:
    try:
        text = payload.decode("utf-8-sig", errors="strict")
    except UnicodeError:
        return None
    if "\x00" in text:
        return None
    if suffix.casefold() in {".html", ".htm"}:
        parser = _VisibleText()
        try:
            parser.feed(text)
            parser.close()
            text = " ".join(parser.parts)
        except Exception:
            return None
    return text.strip()


def _email_body(payload: bytes) -> str:
    message = BytesParser(policy=policy.default).parsebytes(payload)
    parts = message.walk() if message.is_multipart() else (message,)
    text_parts: list[str] = []
    for part in parts:
        if part.get_content_type().casefold() != "text/plain" or part.get_content_disposition() == "attachment":
            continue
        try:
            content = part.get_content()
        except (LookupError, UnicodeError, ValueError):
            continue
        if isinstance(content, str):
            text_parts.append(content)
    return "\n".join(text_parts).strip()


def _catalog_texts(catalog_path: Path, root: Path, results: list[CatalogProcessingResult]) -> Iterator[_CatalogText]:
    uri = catalog_path.resolve().as_uri() + "?mode=ro"
    connection = sqlite3.connect(uri, uri=True)
    connection.row_factory = sqlite3.Row
    try:
        tables = {row[0] for row in connection.execute("SELECT name FROM sqlite_master WHERE type='table'")}
        if "files" in tables:
            rows = connection.execute("SELECT id,path,sha256,mime_type FROM files ORDER BY id")
            for row in rows:
                source_ref = f"file:{row['id']}"
                path = Path(str(row["path"] or ""))
                suffix = path.suffix.casefold()
                if suffix == ".eml":
                    continue
                if suffix not in _SUPPORTED_TEXT_EXTENSIONS:
                    results.append(CatalogProcessingResult(source_ref, "unsupported", "unsupported_text_type"))
                    continue
                payload, status, digest = _read_vault_file(root, str(row["path"] or ""), row["sha256"])
                if payload is None:
                    results.append(CatalogProcessingResult(source_ref, status, digest))
                    continue
                text = _decode_text(payload, suffix)
                if text is None:
                    results.append(CatalogProcessingResult(source_ref, "unsupported", "unsupported_text_encoding"))
                    continue
                if not text:
                    results.append(CatalogProcessingResult(source_ref, "empty", "no_text_content"))
                    continue
                results.append(CatalogProcessingResult(source_ref, "indexed"))
                yield _CatalogText(source_ref, text, {
                    "source_kind": "file",
                    "source_sha256": digest,
                    "filename": path.name[:512],
                    "mime_type": str(row["mime_type"] or "")[:256],
                })

        if "gmail_messages" in tables:
            if "gmail_bodies" in tables:
                rows = connection.execute(
                    "SELECT m.id,m.gmail_id,m.subject,m.sender,m.snippet,m.eml_path,m.raw_sha256,"
                    "substr(b.body_text,1,?) AS body_text "
                    "FROM gmail_messages m LEFT JOIN gmail_bodies b ON b.gmail_message_id=m.id ORDER BY m.id",
                    (_MAX_GMAIL_TEXT_CHARS + 1,),
                )
            else:
                rows = connection.execute(
                    "SELECT m.id,m.gmail_id,m.subject,m.sender,m.snippet,m.eml_path,m.raw_sha256,"
                    "NULL AS body_text FROM gmail_messages m ORDER BY m.id"
                )
            for row in rows:
                ref_id = row["gmail_id"] or row["id"]
                source_ref = f"gmail:{ref_id}"
                body_value = row["body_text"]
                if body_value is not None and not isinstance(body_value, str):
                    results.append(CatalogProcessingResult(source_ref, "failed", "invalid_catalog_body"))
                    continue
                raw_body = body_value or ""
                if len(raw_body) > _MAX_GMAIL_TEXT_CHARS:
                    results.append(CatalogProcessingResult(source_ref, "failed", "text_source_too_large"))
                    continue
                body = raw_body.strip()
                digest = str(row["raw_sha256"] or "")
                if not body and row["eml_path"]:
                    payload, status, value = _read_vault_file(root, str(row["eml_path"]), digest or None)
                    if payload is None:
                        results.append(CatalogProcessingResult(source_ref, status, value))
                        continue
                    digest = value
                    body = _email_body(payload)
                if not body:
                    body = str(row["snippet"] or "").strip()
                subject = str(row["subject"] or "").strip()
                sender = str(row["sender"] or "").strip()
                text = "\n".join(value for value in (subject, sender, body) if value).strip()
                if not text:
                    results.append(CatalogProcessingResult(source_ref, "unsupported", "email_body_unavailable"))
                    continue
                results.append(CatalogProcessingResult(source_ref, "indexed"))
                if not digest:
                    digest = hashlib.sha256(text.encode("utf-8")).hexdigest()
                yield _CatalogText(source_ref, text, {
                    "source_kind": "gmail_message",
                    "source_sha256": digest,
                    "subject": subject[:512],
                })
    finally:
        connection.close()


def _chunks(source: _CatalogText, options: dict[str, object], work_dir: Path) -> Iterator[ArchiveChunk]:
    offset = 0
    chunk_number = 0
    embed_config = LocalEmbeddingConfig(
        enabled=options.get("semantic_enabled") is True,
        executable=options.get("embedding_executable"),
        model=options.get("embedding_model"),
        work_dir=work_dir,
    )
    while offset < len(source.text):
        end = min(offset + _MAX_CHUNK_CHARS, len(source.text))
        text = source.text[offset:end]
        metadata = dict(source.metadata)
        embedding = None
        if embed_config.enabled:
            result = embed_text(text, config=embed_config)
            if result.status != "embedded" or result.embedding is None:
                raise _CatalogEmbeddingError(source.source_ref, result.status, result.reason)
            embedding = result.embedding
            metadata.update(result.metadata or {})
        yield ArchiveChunk(source.source_ref, f"chunk-{chunk_number:06d}", text, metadata, embedding)
        chunk_number += 1
        if end == len(source.text):
            break
        offset = end - _CHUNK_OVERLAP


class _CatalogEmbeddingError(Exception):
    def __init__(self, source_ref: str, status: str, reason: str):
        super().__init__(reason)
        self.source_ref = source_ref
        self.status = status
        self.reason = reason


class _CatalogRebuildIncomplete(Exception):
    pass


class _CatalogSourceUnreadable(Exception):
    pass


def rebuild_catalog_index(root: Path, *, options: dict[str, object]) -> CatalogIndexReport:
    """Rebuild the explicit text/Gmail cache without writing source catalogs."""
    if options.get("text_index_enabled") is not True:
        return CatalogIndexReport((), 0, False)
    catalog_path = Path(root) / "db" / "localvault.sqlite"
    if not catalog_path.is_file():
        return CatalogIndexReport((CatalogProcessingResult("catalog", "unavailable", "source_catalog_missing"),), 0, False)
    try:
        index_path = semantic_index_path(options.get("index_dir"), root, "text")
    except (OSError, ValueError, TypeError):
        return CatalogIndexReport((CatalogProcessingResult("text_index", "unavailable", "private_index_storage_unavailable"),), 0, False)
    try:
        archive = SemanticArchive(index_path)
    except (sqlite3.Error, ValueError) as exc:
        if not is_corrupt_archive_error(exc):
            return CatalogIndexReport((CatalogProcessingResult("text_index", "unavailable", "private_index_storage_unavailable"),), 0, False)
        try:
            discard_corrupt_archive(index_path)
            archive = SemanticArchive(index_path)
        except (OSError, ValueError, TypeError, sqlite3.Error):
            return CatalogIndexReport((CatalogProcessingResult("text_index", "unavailable", "private_index_storage_unavailable"),), 0, False)
    except (OSError, TypeError):
        return CatalogIndexReport((CatalogProcessingResult("text_index", "unavailable", "private_index_storage_unavailable"),), 0, False)

    results: list[CatalogProcessingResult] = []
    indexed_count = 0

    def chunks() -> Iterator[ArchiveChunk]:
        nonlocal indexed_count
        try:
            for source in _catalog_texts(catalog_path, root, results):
                if any(item.status in {"failed", "unavailable", "stale_source"} for item in results):
                    raise _CatalogRebuildIncomplete
                try:
                    for chunk in _chunks(source, options, index_path.parent):
                        indexed_count += 1
                        yield chunk
                except _CatalogEmbeddingError as exc:
                    results.append(CatalogProcessingResult(exc.source_ref, exc.status, exc.reason))
                    raise _CatalogRebuildIncomplete from exc
            if any(item.status in {"failed", "unavailable", "stale_source"} for item in results):
                raise _CatalogRebuildIncomplete
        except sqlite3.Error as exc:
            raise _CatalogSourceUnreadable from exc

    for attempt in (0, 1):
        try:
            archive.rebuild(chunks())
            return CatalogIndexReport(tuple(results), indexed_count, True)
        except _CatalogSourceUnreadable:
            results.clear()
            indexed_count = 0
            results.append(CatalogProcessingResult("catalog", "unavailable", "source_catalog_unreadable"))
            return CatalogIndexReport(tuple(results), indexed_count, False)
        except _CatalogRebuildIncomplete:
            return CatalogIndexReport(tuple(results), indexed_count, False)
        except sqlite3.DatabaseError as exc:
            if isinstance(exc, sqlite3.OperationalError) or attempt:
                results.append(CatalogProcessingResult("text_index", "failed", "index_rebuild_failed"))
                return CatalogIndexReport(tuple(results), indexed_count, False)
            results.clear()
            indexed_count = 0
            try:
                discard_corrupt_archive(index_path)
                archive = SemanticArchive(index_path)
            except (OSError, ValueError, TypeError, sqlite3.Error):
                results.append(CatalogProcessingResult("text_index", "unavailable", "private_index_storage_unavailable"))
                return CatalogIndexReport(tuple(results), indexed_count, False)
        except (OSError, ValueError, sqlite3.Error):
            results.append(CatalogProcessingResult("text_index", "failed", "index_rebuild_failed"))
            return CatalogIndexReport(tuple(results), indexed_count, False)
    return CatalogIndexReport(tuple(results), indexed_count, False)


def _search_key(item: SearchResult) -> tuple[float, str, str, str, str]:
    return (-item.score, item.source_ref.casefold(), item.source_ref, item.chunk_id.casefold(), item.chunk_id)


def search_semantic_indexes(
    root: Path,
    query: str,
    *,
    options: dict[str, object],
    top_k: int = 10,
) -> SemanticSearchReport:
    if not isinstance(query, str) or not query.strip() or len(query) > 4096:
        raise ValueError("query must be a non-empty string of at most 4096 characters")
    if isinstance(top_k, bool) or not isinstance(top_k, int) or not 1 <= top_k <= 50:
        raise ValueError("top_k must be between 1 and 50")

    paths: list[Path] = []
    warnings: list[str] = []
    for kind in ("text", "ocr", "transcription"):
        try:
            path = semantic_index_path(options.get("index_dir"), root, kind)
        except (OSError, ValueError, TypeError):
            continue
        if path.is_file():
            paths.append(path)
    if not paths:
        status = "unavailable" if options.get("semantic_enabled") is True else "disabled"
        enabled = any(
            options.get(kind) is True for kind in ("text_index_enabled", "ocr_enabled", "transcription_enabled")
        )
        return SemanticSearchReport(
            (),
            status,
            "semantic_index_missing" if status == "unavailable" else "",
            index_status="missing" if enabled else "disabled",
        )

    embedding_status = "disabled"
    fallback_reason = ""
    query_embedding = None
    model_sha256 = None
    executable_sha256 = None
    if options.get("semantic_enabled") is True:
        embed_config = LocalEmbeddingConfig(
            True,
            options.get("embedding_executable"),
            options.get("embedding_model"),
            paths[0].parent,
        )
        embedded = embed_text(query, config=embed_config)
        embedding_status = embedded.status
        if embedded.status == "embedded":
            query_embedding = embedded.embedding
            model_sha256 = (embedded.metadata or {}).get("embedding_model_sha256")
            executable_sha256 = (embedded.metadata or {}).get("embedding_executable_sha256")
        else:
            fallback_reason = embedded.reason

    results: list[SearchResult] = []
    readable_indexes = 0
    for path in paths:
        try:
            archive = SemanticArchive(path)
            try:
                results.extend(archive.search(
                    query,
                    query_embedding=query_embedding,
                    embedding_model_sha256=model_sha256,
                    embedding_executable_sha256=executable_sha256,
                    top_k=top_k,
                ))
            except ValueError:
                if query_embedding is None:
                    raise
                results.extend(archive.search(query, top_k=top_k))
                warnings.append("semantic_vector_unavailable")
            readable_indexes += 1
        except (OSError, ValueError, sqlite3.Error):
            warnings.append("semantic_index_unavailable")
    results.sort(key=_search_key)
    return SemanticSearchReport(
        tuple(results[:top_k]),
        embedding_status,
        fallback_reason,
        tuple(sorted(set(warnings))),
        "ready" if readable_indexes else "unavailable",
    )
