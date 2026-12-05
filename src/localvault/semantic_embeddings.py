"""Bounded embeddings through an explicitly configured local executable."""

from __future__ import annotations

from dataclasses import dataclass
from functools import lru_cache
import hashlib
import json
import math
import os
from pathlib import Path
import stat
import subprocess
import tempfile
from threading import Event, Thread


MAX_INPUT_BYTES = 1_000_000
MAX_OUTPUT_BYTES = 128 * 1024
MAX_VECTOR_DIMENSION = 4096
ADAPTER_TIMEOUT_SECONDS = 120


@dataclass(frozen=True, slots=True)
class LocalEmbeddingConfig:
    enabled: bool
    executable: Path | str | None
    model: Path | str | None
    work_dir: Path


@dataclass(frozen=True, slots=True)
class LocalEmbeddingResult:
    embedding: tuple[float, ...] | None
    status: str
    reason: str = ""
    metadata: dict[str, str] | None = None


def _configured_file(value: Path | str | None) -> Path | None:
    if value is None:
        return None
    try:
        path = Path(value)
        if not path.is_absolute() or (os.name == "nt" and path.drive.startswith("\\\\")):
            return None
        for parent in (path, *path.parents):
            if parent.is_symlink() or getattr(parent, "is_junction", lambda: False)():
                return None
            if os.name == "nt":
                reparse_flag = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
                parent_stat = parent.stat(follow_symlinks=False)
                if getattr(parent_stat, "st_file_attributes", 0) & reparse_flag:
                    return None
        path = path.resolve(strict=True)
        if not stat.S_ISREG(path.stat().st_mode):
            return None
        return path
    except (OSError, RuntimeError, TypeError, ValueError):
        return None


@lru_cache(maxsize=32)
def _sha256_file(path: Path, identity: tuple[int, int, int, int]) -> str:
    """Reuse a digest only while the file's observed identity and metadata match."""
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def _parse_constant(value: str) -> float:
    return {"NaN": math.nan, "Infinity": math.inf, "-Infinity": -math.inf}[value]


def _unique_object(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result: dict[str, object] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON key")
        result[key] = value
    return result


def _parse_embedding(payload: bytes) -> tuple[tuple[float, ...] | None, str]:
    try:
        decoded = json.loads(
            payload.decode("utf-8", errors="strict"),
            parse_constant=_parse_constant,
            object_pairs_hook=_unique_object,
        )
    except (UnicodeError, json.JSONDecodeError, ValueError):
        return None, "invalid_adapter_output"
    if not isinstance(decoded, dict) or set(decoded) != {"schema", "embedding"}:
        return None, "invalid_adapter_output"
    if type(decoded["schema"]) is not int or decoded["schema"] != 1:
        return None, "invalid_adapter_output"
    values = decoded["embedding"]
    if not isinstance(values, list) or not 1 <= len(values) <= MAX_VECTOR_DIMENSION:
        return None, "invalid_embedding"
    if any(type(value) not in (int, float) for value in values):
        return None, "invalid_embedding"
    try:
        vector = tuple(float(value) for value in values)
    except (OverflowError, ValueError):
        return None, "invalid_embedding"
    if not all(math.isfinite(value) for value in vector):
        return None, "invalid_embedding"
    return vector, ""


def embed_text(text: str, *, config: LocalEmbeddingConfig) -> LocalEmbeddingResult:
    """Embed one bounded text using only the configured local executable and model."""
    if not config.enabled:
        return LocalEmbeddingResult(None, "disabled", "semantic_processing_disabled")
    if not isinstance(text, str):
        return LocalEmbeddingResult(None, "failed", "invalid_embedding_input")
    if len(text) > MAX_INPUT_BYTES:
        return LocalEmbeddingResult(None, "failed", "embedding_input_too_large")
    try:
        payload = json.dumps({"schema": 1, "text": text}, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    except (UnicodeError, TypeError, ValueError):
        return LocalEmbeddingResult(None, "failed", "invalid_embedding_input")
    if len(payload) > MAX_INPUT_BYTES:
        return LocalEmbeddingResult(None, "failed", "embedding_input_too_large")

    executable = _configured_file(config.executable)
    model = _configured_file(config.model)
    work_dir = Path(config.work_dir)
    if executable is None or model is None or work_dir.is_symlink() or not work_dir.is_dir():
        return LocalEmbeddingResult(None, "unavailable", "local_embedding_configuration_invalid")

    try:
        executable_stat = executable.stat()
        model_stat = model.stat()
        executable_identity = (
            executable_stat.st_dev,
            executable_stat.st_ino,
            executable_stat.st_size,
            executable_stat.st_mtime_ns,
        )
        model_identity = (
            model_stat.st_dev,
            model_stat.st_ino,
            model_stat.st_size,
            model_stat.st_mtime_ns,
        )
        executable_sha256 = _sha256_file(executable, executable_identity)
        model_sha256 = _sha256_file(model, model_identity)
        with tempfile.TemporaryDirectory(prefix="lv-embedding-", dir=work_dir) as temporary:
            output_path = Path(temporary) / "embedding.json"
            with output_path.open("x+b") as output:
                try:
                    process = subprocess.Popen(
                        [str(executable), "--model", str(model)],
                        stdin=subprocess.PIPE,
                        stdout=output,
                        stderr=subprocess.DEVNULL,
                        cwd=temporary,
                        shell=False,
                    )
                except OSError:
                    return LocalEmbeddingResult(None, "unavailable", "local_embedding_executable_unavailable")

                output_limit = Event()
                stop_monitor = Event()

                def monitor_output() -> None:
                    while not stop_monitor.wait(0.01):
                        try:
                            size = os.fstat(output.fileno()).st_size
                        except OSError:
                            return
                        if size > MAX_OUTPUT_BYTES:
                            output_limit.set()
                            try:
                                process.kill()
                            except OSError:
                                pass
                            return
                        if process.poll() is not None:
                            return

                monitor = Thread(target=monitor_output, daemon=True)
                monitor.start()
                try:
                    process.communicate(payload, timeout=ADAPTER_TIMEOUT_SECONDS)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.communicate()
                    return LocalEmbeddingResult(None, "failed", "local_embedding_timeout")
                finally:
                    stop_monitor.set()
                    monitor.join()
                output.flush()
                size = os.fstat(output.fileno()).st_size
                if output_limit.is_set() or size > MAX_OUTPUT_BYTES:
                    return LocalEmbeddingResult(None, "failed", "adapter_output_too_large")
                if process.returncode != 0:
                    return LocalEmbeddingResult(None, "failed", "local_embedding_failed")
                output.seek(0)
                result, error = _parse_embedding(output.read(MAX_OUTPUT_BYTES + 1))
                if result is None:
                    return LocalEmbeddingResult(None, "failed", error)
                metadata = {
                    "embedding_executable_sha256": executable_sha256,
                    "embedding_model_sha256": model_sha256,
                }
                return LocalEmbeddingResult(result, "embedded", metadata=metadata)
    except OSError:
        return LocalEmbeddingResult(None, "unavailable", "local_embedding_unavailable")
