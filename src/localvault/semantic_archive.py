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


class SemanticArchive:
    """Store and search derived chunks in the explicitly supplied SQLite file."""

    def __init__(self, index_path: str | os.PathLike[str]):
        raw_path = os.fspath(index_path)
        if not raw_path or raw_path == ":memory:":
            raise ValueError("a dedicated index-file path is required")
        self._index_path = Path(raw_path)
        self._initialize()

    @contextmanager
    def _connection(self) -> Iterator[sqlite3.Connection]:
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
