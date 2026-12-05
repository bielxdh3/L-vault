from localvault.config import default_config
import hashlib
import json
import os
import subprocess

import pytest

try:
    import localvault.semantic_embeddings as semantic_embeddings
    from localvault.semantic_embeddings import LocalEmbeddingConfig, embed_text
except ImportError:
    semantic_embeddings = None
    LocalEmbeddingConfig = None
    embed_text = None


def test_local_semantic_embedding_is_default_off_and_requires_explicit_paths(tmp_path):
    options = default_config(tmp_path)["semantic_archive"]

    assert options["text_index_enabled"] is False
    assert options["semantic_enabled"] is False
    assert options["embedding_executable"] == ""
    assert options["embedding_model"] == ""


def test_configured_local_adapter_validates_protocol_and_never_uses_a_shell(tmp_path, monkeypatch):
    assert LocalEmbeddingConfig is not None, "local semantic embedding adapter is not implemented"
    executable = tmp_path / "adapter.exe"
    model = tmp_path / "model.bin"
    executable.write_bytes(b"synthetic adapter")
    model.write_bytes(b"synthetic model")
    captured = {}

    class FakeProcess:
        returncode = 0

        def communicate(self, input, timeout):
            captured["input"] = input
            captured["timeout"] = timeout
            captured["stdout"].write(b'{"schema":1,"embedding":[0.75,-0.25]}')

        def poll(self):
            return self.returncode

        def kill(self):
            self.returncode = -9

    def fake_popen(arguments, **kwargs):
        captured["arguments"] = arguments
        captured["shell"] = kwargs["shell"]
        captured["stdout"] = kwargs["stdout"]
        return FakeProcess()

    monkeypatch.setattr(subprocess, "Popen", fake_popen)
    result = embed_text(
        "conceptually related cat archive",
        config=LocalEmbeddingConfig(True, executable, model, tmp_path),
    )

    assert result.status == "embedded", result.reason
    assert result.embedding == (0.75, -0.25)
    assert captured["arguments"] == [str(executable), "--model", str(model)]
    assert captured["shell"] is False
    assert json.loads(captured["input"]) == {"schema": 1, "text": "conceptually related cat archive"}
    assert captured["timeout"] <= 120
    assert result.metadata["embedding_model_sha256"]
    assert result.metadata["embedding_executable_sha256"]


def test_embedding_fingerprints_are_reused_until_file_metadata_changes(tmp_path, monkeypatch):
    executable = tmp_path / "adapter.exe"
    model = tmp_path / "model.bin"
    executable.write_bytes(b"synthetic adapter")
    model.write_bytes(b"synthetic model")
    file_hashes = []
    real_file_digest = hashlib.file_digest

    def counted_file_digest(handle, digest, *, _bufsize=2**18):
        file_hashes.append(handle.name)
        return real_file_digest(handle, digest, _bufsize=_bufsize)

    class FakeProcess:
        returncode = 0

        def __init__(self, stdout):
            self.stdout = stdout

        def communicate(self, input, timeout):
            self.stdout.write(b'{"schema":1,"embedding":[0.5]}')

        def poll(self):
            return self.returncode

        def kill(self):
            self.returncode = -9

    monkeypatch.setattr(semantic_embeddings.hashlib, "file_digest", counted_file_digest)
    monkeypatch.setattr(
        subprocess,
        "Popen",
        lambda arguments, **kwargs: FakeProcess(kwargs["stdout"]),
    )
    config = LocalEmbeddingConfig(True, executable, model, tmp_path)

    first = embed_text("first chunk", config=config)
    second = embed_text("second chunk", config=config)

    assert first.status == second.status == "embedded"
    assert first.metadata == second.metadata
    assert len(file_hashes) == 2

    previous_stat = model.stat()
    model.write_bytes(b"updated model!!")
    os.utime(model, ns=(previous_stat.st_atime_ns, previous_stat.st_mtime_ns + 2_000_000_000))
    updated_stat = model.stat()
    assert updated_stat.st_size == previous_stat.st_size
    assert updated_stat.st_mtime_ns != previous_stat.st_mtime_ns
    updated = embed_text("third chunk", config=config)

    assert updated.status == "embedded"
    assert updated.metadata["embedding_executable_sha256"] == first.metadata["embedding_executable_sha256"]
    assert updated.metadata["embedding_model_sha256"] != first.metadata["embedding_model_sha256"]
    assert len(file_hashes) == 3


@pytest.mark.parametrize(
    ("response", "reason"),
    [
        (b"not json", "invalid_adapter_output"),
        (b'{"schema":1,"embedding":[true]}', "invalid_embedding"),
        (b'{"schema":1,"embedding":[NaN]}', "invalid_embedding"),
        (b'{"schema":1,"embedding":[' + b"9" * 4000 + b"]}", "invalid_embedding"),
        (b'{"schema":1,"embedding":[]}', "invalid_embedding"),
        (b'{"schema":1,"embedding":[' + b"0," * 4096 + b"0]}", "invalid_embedding"),
        (b'{"schema":1,"embedding":[1],"unexpected":true}', "invalid_adapter_output"),
    ],
)
def test_invalid_adapter_json_and_vectors_are_rejected(tmp_path, monkeypatch, response, reason):
    assert LocalEmbeddingConfig is not None, "local semantic embedding adapter is not implemented"
    executable = tmp_path / "adapter.exe"
    model = tmp_path / "model.bin"
    executable.write_bytes(b"synthetic adapter")
    model.write_bytes(b"synthetic model")

    class FakeProcess:
        returncode = 0

        def communicate(self, input, timeout):
            self.stdout.write(response)

        def poll(self):
            return self.returncode

        def kill(self):
            self.returncode = -9

    def fake_popen(arguments, **kwargs):
        process = FakeProcess()
        process.stdout = kwargs["stdout"]
        return process

    monkeypatch.setattr(subprocess, "Popen", fake_popen)
    result = embed_text("test", config=LocalEmbeddingConfig(True, executable, model, tmp_path))

    assert result.status == "failed"
    assert result.reason == reason
    assert result.embedding is None


def test_remote_or_missing_adapter_configuration_falls_back_without_execution(tmp_path, monkeypatch):
    assert LocalEmbeddingConfig is not None, "local semantic embedding adapter is not implemented"
    calls = []
    monkeypatch.setattr(subprocess, "Popen", lambda *args, **kwargs: calls.append(args))

    result = embed_text(
        "local query",
        config=LocalEmbeddingConfig(True, "https://example.invalid/embed", tmp_path / "missing.bin", tmp_path),
    )

    assert result.status == "unavailable"
    assert result.embedding is None
    assert result.reason == "local_embedding_configuration_invalid"
    assert calls == []


def test_adapter_output_is_capped(tmp_path, monkeypatch):
    assert LocalEmbeddingConfig is not None, "local semantic embedding adapter is not implemented"
    executable = tmp_path / "adapter.exe"
    model = tmp_path / "model.bin"
    executable.write_bytes(b"synthetic adapter")
    model.write_bytes(b"synthetic model")

    class FakeProcess:
        returncode = 0

        def communicate(self, input, timeout):
            self.stdout.write(b"{" + b" " * (1024 * 1024))

        def poll(self):
            return self.returncode

        def kill(self):
            self.returncode = -9

    def fake_popen(arguments, **kwargs):
        process = FakeProcess()
        process.stdout = kwargs["stdout"]
        return process

    monkeypatch.setattr(subprocess, "Popen", fake_popen)
    result = embed_text("test", config=LocalEmbeddingConfig(True, executable, model, tmp_path))

    assert result.status == "failed"
    assert result.reason == "adapter_output_too_large"
    assert result.embedding is None


def test_adapter_timeout_returns_failure_without_accepting_partial_output(tmp_path, monkeypatch):
    assert LocalEmbeddingConfig is not None, "local semantic embedding adapter is not implemented"
    executable = tmp_path / "adapter.exe"
    model = tmp_path / "model.bin"
    executable.write_bytes(b"synthetic adapter")
    model.write_bytes(b"synthetic model")

    class TimedOutProcess:
        returncode = None

        def communicate(self, input=None, timeout=None):
            if self.returncode is None:
                raise subprocess.TimeoutExpired("synthetic adapter", timeout)

        def poll(self):
            return self.returncode

        def kill(self):
            self.returncode = -9

    monkeypatch.setattr(subprocess, "Popen", lambda arguments, **kwargs: TimedOutProcess())
    result = embed_text("synthetic query", config=LocalEmbeddingConfig(True, executable, model, tmp_path))

    assert result.status == "failed"
    assert result.reason == "local_embedding_timeout"
    assert result.embedding is None
