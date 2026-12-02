"""A rebuildable, local-only search cache for caller-supplied text chunks.

Always pass a dedicated derived-index path; this module has no vault-catalog
default and never reads source files or calls an embedding provider.
"""

from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass
import json
import math
import os
from pathlib import Path
import re
import sqlite3
import stat
from typing import Iterable, Iterator, Mapping, Sequence


_APPLICATION_ID = 0x4C564958
_SCHEMA_VERSION = 1
_MAX_TOP_K = 50
_MAX_VECTOR_DIMENSION = 4096
_MAX_SOURCE_REF = 1024
_MAX_CHUNK_ID = 256
_MAX_TEXT_CHARS = 100_000
_MAX_METADATA_BYTES = 8192
_TOKEN = re.compile(r"\w+", re.UNICODE)
_SQLITE_SIDECARS = ("-journal", "-wal", "-shm")


@dataclass(frozen=True, slots=True)
class ArchiveChunk:
    source_ref: str
    chunk_id: str
    text: str
    metadata: Mapping[str, object] | None = None
    embedding: Sequence[float] | None = None


@dataclass(frozen=True, slots=True)
class SearchResult:
    source_ref: str
    chunk_id: str
    text: str
    metadata: dict[str, object]
    score: float
    lexical_score: float | None
    vector_score: float | None
    evidence: str


def _sidecar_paths(index_path: Path) -> tuple[Path, ...]:
    return tuple(Path(f"{index_path}{suffix}") for suffix in _SQLITE_SIDECARS)


def _secure_posix_file(path: Path, *, create: bool = False) -> None:
    try:
        original = path.lstat()
    except FileNotFoundError:
        if not create:
            raise PermissionError("semantic index storage file is missing")
        try:
            descriptor = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        except FileExistsError as exc:
            raise PermissionError("semantic index storage path changed during creation") from exc
        try:
            os.fchmod(descriptor, 0o600)
            info = os.fstat(descriptor)
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_nlink != 1:
                raise PermissionError("semantic index storage file is not privately owned")
            if stat.S_IMODE(info.st_mode) != 0o600:
                raise PermissionError("semantic index storage file permissions are not private")
        finally:
            os.close(descriptor)
        return

    if not stat.S_ISREG(original.st_mode) or original.st_uid != os.geteuid() or original.st_nlink != 1:
        raise PermissionError("semantic index storage path is not a private regular file")
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    try:
        descriptor = os.open(path, flags)
    except OSError as exc:
        raise PermissionError("semantic index storage file could not be verified") from exc
    try:
        info = os.fstat(descriptor)
        if not os.path.samestat(original, info) or not stat.S_ISREG(info.st_mode):
            raise PermissionError("semantic index storage path changed during verification")
        if info.st_uid != os.geteuid() or info.st_nlink != 1:
            raise PermissionError("semantic index storage file is not privately owned")
        os.fchmod(descriptor, 0o600)
        info = os.fstat(descriptor)
        if stat.S_IMODE(info.st_mode) != 0o600:
            raise PermissionError("semantic index storage file permissions are not private")
    finally:
        os.close(descriptor)


def _verify_posix_storage(index_path: Path, *, create: bool) -> None:
    try:
        directory = index_path.parent.lstat()
    except OSError as exc:
        raise PermissionError("semantic index parent directory could not be verified") from exc
    if not stat.S_ISDIR(directory.st_mode) or directory.st_uid != os.geteuid():
        raise PermissionError("semantic index parent directory is not privately owned")
    mode = stat.S_IMODE(directory.st_mode)
    if mode & 0o077 or mode & 0o700 != 0o700:
        raise PermissionError("semantic index parent directory permissions are not private")

    _secure_posix_file(index_path, create=create)
    for sidecar in _sidecar_paths(index_path):
        if sidecar.exists() or sidecar.is_symlink():
            _secure_posix_file(sidecar)


def _verify_windows_storage(index_path: Path, *, create: bool) -> None:
    from .clone_runtime_security import (
        ADMINISTRATORS_SID,
        CREATOR_OWNER_SID,
        OWNER_RIGHTS_SID,
        SYSTEM_SID,
        _is_inherit_only,
        _query_acl_facts,
    )

    paths = (index_path.parent, index_path, *_sidecar_paths(index_path))

    def verify_rows(rows: list[dict[str, object]], *, allow_missing_index: bool) -> None:
        if len(rows) != len(paths):
            raise PermissionError("semantic index Windows ACL evidence is incomplete")
        caller_sid = str(rows[0].get("caller_sid", ""))
        if not caller_sid:
            raise PermissionError("semantic index Windows ACL owner could not be identified")
        allowed = {caller_sid, SYSTEM_SID, ADMINISTRATORS_SID, OWNER_RIGHTS_SID}
        for offset, row in enumerate(rows):
            exists = row.get("exists") is True
            if not exists:
                if offset == 1 and not allow_missing_index:
                    raise PermissionError("semantic index file is missing")
                continue
            if row.get("reparse") is True:
                raise PermissionError("semantic index storage path contains a reparse point")
            if row.get("is_directory") is not (offset == 0):
                raise PermissionError("semantic index storage path has an unexpected file type")
            if offset == 0 and row.get("protected") is not True:
                raise PermissionError("semantic index parent ACL inherits unverified permissions")
            if row.get("caller_sid") != caller_sid or row.get("owner_sid") != caller_sid:
                raise PermissionError("semantic index storage path is not owned by the current user")
            rules = row.get("rules")
            if not isinstance(rules, list) or not rules:
                raise PermissionError("semantic index Windows ACL could not be read")
            current_user_access = False
            current_user_file_inheritance = False
            for rule in rules:
                if not isinstance(rule, dict):
                    raise PermissionError("semantic index Windows ACL entry could not be read")
                if not rule.get("allow"):
                    continue
                sid = str(rule.get("sid", ""))
                if sid == caller_sid:
                    current_user_access = True
                    if offset == 0 and "objectinherit" in str(rule.get("inheritance", "")).casefold():
                        current_user_file_inheritance = True
                if sid in allowed:
                    continue
                if offset == 0 and sid == CREATOR_OWNER_SID and _is_inherit_only(rule):
                    continue
                raise PermissionError("semantic index storage ACL is not private; another principal has access")
            if not current_user_access:
                raise PermissionError("semantic index current-user ACL access could not be verified")
            if offset == 0 and not current_user_file_inheritance:
                raise PermissionError("semantic index parent ACL file inheritance could not be verified")

    try:
        rows = _query_acl_facts(list(paths))
        verify_rows(rows, allow_missing_index=create)
        if rows[1].get("exists") is not True:
            descriptor = os.open(index_path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
            os.close(descriptor)
            rows = _query_acl_facts(list(paths))
            verify_rows(rows, allow_missing_index=False)
    except PermissionError:
        raise
    except Exception as exc:
        raise PermissionError("semantic index Windows ACL could not be verified") from exc


def _verify_private_storage(index_path: Path, *, create: bool = False) -> None:
    if os.name == "posix":
        _verify_posix_storage(index_path, create=create)
    elif os.name == "nt":
        _verify_windows_storage(index_path, create=create)
    else:
        raise PermissionError("semantic index private storage is unsupported on this platform")


class SemanticArchive:
    """Store derived chunks in an explicitly supplied, privately permissioned SQLite file."""

    def __init__(self, index_path: str | os.PathLike[str]):
        raw_path = os.fspath(index_path)
        if not raw_path or raw_path == ":memory:":
            raise ValueError("a dedicated index-file path is required")
        self._index_path = Path(raw_path)
        _verify_private_storage(self._index_path, create=True)
        self._initialize()

    @contextmanager
    def _connection(self) -> Iterator[sqlite3.Connection]:
        _verify_private_storage(self._index_path)
        conn = sqlite3.connect(self._index_path, timeout=5.0)
        conn.row_factory = sqlite3.Row
        try:
            yield conn
            conn.commit()
        except BaseException:
            conn.rollback()
            raise
        finally:
            conn.close()

    def _initialize(self) -> None:
        with self._connection() as conn:
            app_id = conn.execute("PRAGMA application_id").fetchone()[0]
            version = conn.execute("PRAGMA user_version").fetchone()[0]
            tables = {
                row[0]
                for row in conn.execute(
                    "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'"
                )
            }
            if app_id == 0 and version == 0 and not tables:
                conn.execute(f"PRAGMA application_id = {_APPLICATION_ID}")
                conn.execute(f"PRAGMA user_version = {_SCHEMA_VERSION}")
                conn.execute(
                    "CREATE TABLE chunks ("
                    "source_ref TEXT NOT NULL, chunk_id TEXT NOT NULL, text TEXT NOT NULL, "
                    "metadata TEXT NOT NULL, embedding TEXT, "
                    "PRIMARY KEY (source_ref, chunk_id))"
                )
                conn.execute(
                    "CREATE TABLE archive_state (key TEXT PRIMARY KEY, value TEXT NOT NULL)"
                )
            elif app_id != _APPLICATION_ID or version != _SCHEMA_VERSION:
                raise ValueError("index path is not an initialized semantic archive")
            elif tables != {"chunks", "archive_state"}:
                raise ValueError("semantic archive schema is incomplete or unexpected")

    @staticmethod
    def _validate_ref(value: str, name: str, limit: int) -> str:
        if not isinstance(value, str) or not value or len(value) > limit or "\x00" in value:
            raise ValueError(f"{name} must be a non-empty string of at most {limit} characters")
        return value

    @classmethod
    def _validate_vector(cls, value: Sequence[float] | None) -> tuple[float, ...] | None:
        if value is None:
            return None
        if isinstance(value, (str, bytes, bytearray)) or not isinstance(value, Sequence) or not value:
            raise ValueError("embedding must be a non-empty sequence of finite numbers")
        if len(value) > _MAX_VECTOR_DIMENSION:
            raise ValueError("embedding dimension exceeds the supported maximum")
        vector: list[float] = []
        for item in value:
            if isinstance(item, bool) or not isinstance(item, (int, float)):
                raise ValueError("embedding values must be finite numbers")
            try:
                number = float(item)
            except OverflowError as exc:
                raise ValueError("embedding values must be finite numbers") from exc
            if not math.isfinite(number):
                raise ValueError("embedding values must be finite numbers")
            vector.append(number)
        if not any(vector):
            raise ValueError("embedding must have a non-zero norm")
        return tuple(vector)

    @staticmethod
    def _validate_metadata(value: Mapping[str, object] | None) -> tuple[dict[str, object], str]:
        if value is None:
            result: dict[str, object] = {}
        elif isinstance(value, Mapping) and len(value) <= 64:
            result = {}
            for key, item in value.items():
                if not isinstance(key, str) or not key or len(key) > 64 or "\x00" in key:
                    raise ValueError("metadata keys must be short non-empty strings")
                if isinstance(item, bool) or item is None or isinstance(item, str) or isinstance(item, int):
                    if isinstance(item, str) and len(item) > 512:
                        raise ValueError("metadata string values are limited to 512 characters")
                elif isinstance(item, float) and math.isfinite(item):
                    pass
                else:
                    raise ValueError("metadata values must be finite JSON scalar values")
                result[key] = item
        else:
            raise ValueError("metadata must be a mapping with at most 64 entries")
        encoded = json.dumps(result, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False)
        if len(encoded.encode("utf-8")) > _MAX_METADATA_BYTES:
            raise ValueError("encoded metadata exceeds the supported size")
        return result, encoded

    @classmethod
    def _validated_chunk(cls, chunk: ArchiveChunk) -> tuple[str, str, str, str, tuple[float, ...] | None]:
        if not isinstance(chunk, ArchiveChunk):
            raise TypeError("chunks must be ArchiveChunk values")
        source_ref = cls._validate_ref(chunk.source_ref, "source_ref", _MAX_SOURCE_REF)
        chunk_id = cls._validate_ref(chunk.chunk_id, "chunk_id", _MAX_CHUNK_ID)
        if not isinstance(chunk.text, str) or len(chunk.text) > _MAX_TEXT_CHARS:
            raise ValueError(f"text must be a string of at most {_MAX_TEXT_CHARS} characters")
        _, metadata_json = cls._validate_metadata(chunk.metadata)
        vector = cls._validate_vector(chunk.embedding)
        return source_ref, chunk_id, chunk.text, metadata_json, vector

    @staticmethod
    def _dimension(conn: sqlite3.Connection) -> int | None:
        row = conn.execute("SELECT value FROM archive_state WHERE key = 'vector_dimension'").fetchone()
        if row is None:
            return None
        try:
            value = int(row[0])
        except (TypeError, ValueError) as exc:
            raise ValueError("stored vector dimension is malformed") from exc
        if value < 1 or value > _MAX_VECTOR_DIMENSION:
            raise ValueError("stored vector dimension is malformed")
        return value

    @classmethod
    def _store_chunk(cls, conn: sqlite3.Connection, row: tuple[str, str, str, str, tuple[float, ...] | None]) -> None:
        source_ref, chunk_id, text, metadata_json, vector = row
        dimension = cls._dimension(conn)
        if vector is not None:
            if dimension is not None and dimension != len(vector):
                raise ValueError("embedding dimension does not match this index")
            if dimension is None:
                conn.execute(
                    "INSERT INTO archive_state (key, value) VALUES ('vector_dimension', ?)",
                    (str(len(vector)),),
                )
        conn.execute(
            "INSERT INTO chunks (source_ref, chunk_id, text, metadata, embedding) VALUES (?, ?, ?, ?, ?) "
            "ON CONFLICT (source_ref, chunk_id) DO UPDATE SET "
            "text=excluded.text, metadata=excluded.metadata, embedding=excluded.embedding",
            (source_ref, chunk_id, text, metadata_json,
             json.dumps(vector, separators=(",", ":"), allow_nan=False) if vector is not None else None),
        )
        if vector is None:
            cls._clear_unused_dimension(conn)

    @staticmethod
    def _clear_unused_dimension(conn: sqlite3.Connection) -> None:
        if conn.execute("SELECT 1 FROM chunks WHERE embedding IS NOT NULL LIMIT 1").fetchone() is None:
            conn.execute("DELETE FROM archive_state WHERE key = 'vector_dimension'")

    def upsert(self, chunk: ArchiveChunk) -> None:
        row = self._validated_chunk(chunk)
        with self._connection() as conn:
            self._store_chunk(conn, row)

    def delete(self, source_ref: str, chunk_id: str | None = None) -> int:
        source_ref = self._validate_ref(source_ref, "source_ref", _MAX_SOURCE_REF)
        if chunk_id is not None:
            chunk_id = self._validate_ref(chunk_id, "chunk_id", _MAX_CHUNK_ID)
        with self._connection() as conn:
            if chunk_id is None:
                cursor = conn.execute("DELETE FROM chunks WHERE source_ref = ?", (source_ref,))
            else:
                cursor = conn.execute(
                    "DELETE FROM chunks WHERE source_ref = ? AND chunk_id = ?", (source_ref, chunk_id)
                )
            self._clear_unused_dimension(conn)
            return cursor.rowcount

    def reset(self) -> None:
        with self._connection() as conn:
            conn.execute("DELETE FROM chunks")
            conn.execute("DELETE FROM archive_state")

    def rebuild(self, chunks: Iterable[ArchiveChunk]) -> None:
        with self._connection() as conn:
            conn.execute("DELETE FROM chunks")
            conn.execute("DELETE FROM archive_state")
            for chunk in chunks:
                self._store_chunk(conn, self._validated_chunk(chunk))

    @staticmethod
    def _tokens(text: str) -> set[str]:
        return {token.casefold() for token in _TOKEN.findall(text)}

    @staticmethod
    def _cosine(left: tuple[float, ...], right: tuple[float, ...]) -> float:
        left_scale = max(abs(value) for value in left)
        right_scale = max(abs(value) for value in right)
        left_unit = tuple(value / left_scale for value in left)
        right_unit = tuple(value / right_scale for value in right)
        dot = math.fsum(a * b for a, b in zip(left_unit, right_unit, strict=True))
        left_norm = math.sqrt(math.fsum(value * value for value in left_unit))
        right_norm = math.sqrt(math.fsum(value * value for value in right_unit))
        return min(1.0, max(-1.0, dot / (left_norm * right_norm)))

    @classmethod
    def _stored_vector(cls, value: str, expected_dimension: int) -> tuple[float, ...]:
        try:
            decoded = json.loads(value)
        except (TypeError, json.JSONDecodeError) as exc:
            raise ValueError("stored embedding is malformed") from exc
        vector = cls._validate_vector(decoded)
        if vector is None or len(vector) != expected_dimension:
            raise ValueError("stored embedding dimension is malformed")
        return vector

    def search(
        self,
        query: str,
        *,
        query_embedding: Sequence[float] | None = None,
        top_k: int = 10,
    ) -> list[SearchResult]:
        if not isinstance(query, str) or len(query) > 4096:
            raise ValueError("query must be a string of at most 4096 characters")
        if isinstance(top_k, bool) or not isinstance(top_k, int) or not 1 <= top_k <= _MAX_TOP_K:
            raise ValueError(f"top_k must be between 1 and {_MAX_TOP_K}")
        query_vector = self._validate_vector(query_embedding)
        terms = self._tokens(query)
        if not terms and query_vector is None:
            raise ValueError("provide searchable query text or a query embedding")

        results: list[SearchResult] = []
        with self._connection() as conn:
            dimension = self._dimension(conn)
            if query_vector is not None and dimension is not None and len(query_vector) != dimension:
                raise ValueError("query embedding dimension does not match this index")
            for row in conn.execute(
                "SELECT source_ref, chunk_id, text, metadata, embedding FROM chunks"
            ):
                text_terms = self._tokens(row["text"])
                matches = terms & text_terms
                lexical_score = len(matches) / len(terms) if matches else None
                vector_score = None
                stored_vector = None
                if row["embedding"] is not None:
                    if dimension is None:
                        raise ValueError("stored embedding dimension is missing")
                    stored_vector = self._stored_vector(row["embedding"], dimension)
                if query_vector is not None and stored_vector is not None:
                    vector_score = self._cosine(query_vector, stored_vector)
                if lexical_score is None and vector_score is None:
                    continue
                scores = [score for score in (lexical_score, vector_score) if score is not None]
                score = math.fsum(scores) / len(scores)
                evidence = "hybrid" if lexical_score is not None and vector_score is not None else (
                    "lexical" if lexical_score is not None else "vector"
                )
                try:
                    metadata = json.loads(row["metadata"])
                except (TypeError, json.JSONDecodeError) as exc:
                    raise ValueError("stored metadata is malformed") from exc
                metadata, _ = self._validate_metadata(metadata)
                results.append(SearchResult(
                    source_ref=row["source_ref"],
                    chunk_id=row["chunk_id"],
                    text=row["text"],
                    metadata=metadata,
                    score=score,
                    lexical_score=lexical_score,
                    vector_score=vector_score,
                    evidence=evidence,
                ))
        results.sort(key=lambda item: (-item.score, item.source_ref.casefold(), item.source_ref,
                                       item.chunk_id.casefold(), item.chunk_id))
        return results[:top_k]
