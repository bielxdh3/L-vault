from __future__ import annotations

import hashlib
import os
import subprocess
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest
from PIL import Image

from localvault import previews


def _make_photo(path: Path, color: tuple[int, int, int]) -> None:
    image = Image.effect_noise((1200, 900), 90).convert("RGB")
    overlay = Image.new("RGB", image.size, color)
    image = Image.blend(image, overlay, 0.2)
    exif = Image.Exif()
    exif[306] = "2026:12:08 04:00:00"
    exif[34853] = {
        1: "N",
        2: (37.0, 48.0, 0.0),
        3: "W",
        4: (122.0, 24.0, 0.0),
    }
    image.save(path, format="JPEG", quality=94, exif=exif)


def _make_decoded_frame(path: Path) -> None:
    exif = Image.Exif()
    exif[306] = "2026:12:08 04:00:00"
    Image.new("RGB", (800, 600), (20, 90, 160)).save(path, format="JPEG", exif=exif)


def test_photo_preview_is_small_metadata_free_and_keeps_original_unchanged(tmp_path: Path):
    source = tmp_path / "private-photo.jpg"
    cache = tmp_path / "cache"
    _make_photo(source, (180, 30, 60))
    source_bytes = source.read_bytes()
    source_digest = hashlib.sha256(source_bytes).hexdigest()
    source_mtime = source.stat().st_mtime_ns

    with Image.open(source) as original:
        gps = original.getexif().get_ifd(34853)
        assert gps[1] == "N"

    preview = previews.generate_preview(source, cache, "photo")

    assert preview is not None
    assert preview.relative_to(cache).as_posix() == f"v2/photo-jpeg/{source_digest}.jpg"
    with Image.open(preview) as image:
        assert image.format == "JPEG"
        assert image.width <= 480 and image.height <= 480
        assert image.getexif() == {}
        assert "exif" not in image.info
    assert preview.stat().st_size < len(source_bytes)
    assert source.read_bytes() == source_bytes
    assert hashlib.sha256(source.read_bytes()).hexdigest() == source_digest
    assert source.stat().st_mtime_ns == source_mtime


def test_preview_cache_reuses_same_content_and_tracks_replacement_hash(tmp_path: Path):
    source = tmp_path / "replace-me.jpg"
    cache = tmp_path / "cache"
    _make_photo(source, (200, 15, 25))
    original_stat = source.stat()
    first = previews.generate_preview(source, cache, "photo")
    second = previews.generate_preview(source, cache, "photo")
    assert first == second

    _make_photo(source, (15, 25, 200))
    os.utime(source, ns=(original_stat.st_atime_ns, original_stat.st_mtime_ns))
    replacement_digest = hashlib.sha256(source.read_bytes()).hexdigest()
    replacement = previews.generate_preview(source, cache, "photo")

    assert replacement is not None
    assert replacement != first
    assert replacement.name == f"{replacement_digest}.jpg"


def test_corrupt_missing_and_unsupported_sources_are_unavailable(tmp_path: Path):
    corrupt = tmp_path / "corrupt.jpg"
    corrupt.write_bytes(b"not an image")

    assert previews.generate_preview(corrupt, tmp_path / "cache", "photo") is None
    assert previews.generate_preview(tmp_path / "missing.jpg", tmp_path / "cache", "photo") is None
    assert previews.generate_preview(corrupt, tmp_path / "cache", "document") is None


def test_photo_pixel_ceiling_rejects_oversized_decode(tmp_path: Path, monkeypatch):
    source = tmp_path / "large-photo.jpg"
    _make_photo(source, (20, 40, 60))
    monkeypatch.setattr(previews, "MAX_PHOTO_PIXELS", 1_000)

    assert previews.generate_preview(source, tmp_path / "cache", "photo") is None
    assert not list((tmp_path / "cache").rglob("*.jpg"))


def test_photo_decoded_memory_ceiling_rejects_oversized_decode(tmp_path: Path, monkeypatch):
    source = tmp_path / "large-photo.jpg"
    _make_photo(source, (20, 40, 60))
    monkeypatch.setattr(previews, "MAX_DECODED_IMAGE_BYTES_PER_JOB", 4, raising=False)

    assert previews.generate_preview(source, tmp_path / "cache", "photo") is None
    assert not list((tmp_path / "cache").rglob("*.jpg"))


def test_video_preview_uses_fixed_local_ffmpeg_and_reencodes_without_metadata(tmp_path: Path, monkeypatch):
    source = tmp_path / "local-video.mp4"
    source.write_bytes(b"synthetic local video bytes")
    original = source.read_bytes()
    original_digest = hashlib.sha256(original).hexdigest()
    original_mtime = source.stat().st_mtime_ns
    local_ffmpeg = tmp_path / "ffmpeg.exe"
    captured: dict[str, object] = {}

    def fake_run(command, **kwargs):
        captured["command"] = command
        captured["kwargs"] = kwargs
        _make_decoded_frame(Path(command[-1]))
        return subprocess.CompletedProcess(command, 0)

    monkeypatch.setattr(previews.shutil, "which", lambda _name: str(local_ffmpeg))
    monkeypatch.setattr(previews.subprocess, "run", fake_run)

    preview = previews.generate_preview(source, tmp_path / "cache", "video")

    assert preview is not None
    video_digest = hashlib.sha256(original).hexdigest()
    assert preview.relative_to(tmp_path / "cache").as_posix() == f"v2/video-jpeg/{video_digest}.jpg"
    command = captured["command"]
    kwargs = captured["kwargs"]
    assert command[0] == str(local_ffmpeg)
    assert command[command.index("-i") + 1] == str(source)
    assert "-nostdin" in command
    assert command[command.index("-threads") + 1] == "1"
    assert command[command.index("-frames:v") + 1] == "1"
    assert command[command.index("-map_metadata") + 1] == "-1"
    assert command[command.index("-max_pixels") + 1] == "20000000"
    assert kwargs["timeout"] == 8
    assert kwargs["shell"] is False
    with Image.open(preview) as image:
        assert image.size == (480, 360)
        assert image.getexif() == {}
    assert source.read_bytes() == original
    assert hashlib.sha256(source.read_bytes()).hexdigest() == original_digest
    assert source.stat().st_mtime_ns == original_mtime


def test_video_preview_falls_back_when_ffmpeg_is_missing_or_times_out(tmp_path: Path, monkeypatch):
    source = tmp_path / "local-video.mp4"
    source.write_bytes(b"synthetic local video bytes")
    cache = tmp_path / "cache"
    monkeypatch.setattr(previews.shutil, "which", lambda _name: None)
    assert previews.generate_preview(source, cache, "video") is None

    monkeypatch.setattr(previews.shutil, "which", lambda _name: "ffmpeg")
    monkeypatch.setattr(
        previews.subprocess,
        "run",
        lambda command, **_kwargs: (_ for _ in ()).throw(subprocess.TimeoutExpired(command, 8)),
    )
    assert previews.generate_preview(source, cache, "video") is None

    monkeypatch.setattr(
        previews.subprocess,
        "run",
        lambda command, **_kwargs: subprocess.CompletedProcess(command, 1),
    )
    assert previews.generate_preview(source, cache, "video") is None
    assert not list(cache.rglob("*.jpg"))


def test_cache_pruning_removes_least_recently_used_files_to_byte_cap(tmp_path: Path, monkeypatch):
    cache = tmp_path / "cache"
    cache_dir = cache / "v1" / "photo-jpeg"
    cache_dir.mkdir(parents=True)
    old_cache_dir = cache / "v0" / "photo-jpeg"
    old_cache_dir.mkdir(parents=True)
    files = [old_cache_dir / "0.jpg", cache_dir / "1.jpg", cache_dir / "2.jpg"]
    for index, path in enumerate(files, start=1):
        path.write_bytes(bytes([index]) * 40)
        os.utime(path, ns=(index * 1_000_000_000, index * 1_000_000_000))
    monkeypatch.setattr(previews, "MAX_CACHE_BYTES", 80)

    previews._prune_cache(cache)

    assert not files[0].exists()
    assert files[1].exists() and files[2].exists()
    assert sum(path.stat().st_size for path in cache.rglob("*.jpg")) <= 80


def test_video_decoder_work_never_exceeds_two_concurrent_jobs(tmp_path: Path, monkeypatch):
    sources = []
    for index in range(3):
        source = tmp_path / f"local-video-{index}.mp4"
        source.write_bytes(f"synthetic local video {index}".encode())
        sources.append(source)

    lock = threading.Lock()
    active = 0
    max_active = 0

    def fake_run(command, **_kwargs):
        nonlocal active, max_active
        with lock:
            active += 1
            max_active = max(max_active, active)
        time.sleep(0.05)
        _make_decoded_frame(Path(command[-1]))
        with lock:
            active -= 1
        return subprocess.CompletedProcess(command, 0)

    monkeypatch.setattr(previews.shutil, "which", lambda _name: "ffmpeg")
    monkeypatch.setattr(previews.subprocess, "run", fake_run)
    cache = tmp_path / "cache"

    with ThreadPoolExecutor(max_workers=3) as pool:
        results = list(pool.map(lambda source: previews.generate_preview(source, cache, "video"), sources))

    assert all(results)
    assert max_active <= 2


def test_generator_version_change_invalidates_cached_preview(tmp_path: Path, monkeypatch):
    source = tmp_path / "photo.jpg"
    cache = tmp_path / "cache"
    _make_photo(source, (40, 80, 120))

    monkeypatch.setattr(previews, "PREVIEW_VERSION", "v1")
    version_one = previews.generate_preview(source, cache, "photo")
    monkeypatch.setattr(previews, "PREVIEW_VERSION", "v2")
    version_two = previews.generate_preview(source, cache, "photo")

    assert version_one is not None and version_two is not None
    assert version_one != version_two
    assert version_one.relative_to(cache).as_posix().startswith("v1/photo-jpeg/")
    assert version_two.relative_to(cache).as_posix().startswith("v2/photo-jpeg/")


def test_oversized_input_is_rejected_before_decoding(tmp_path: Path, monkeypatch):
    source = tmp_path / "oversized.jpg"
    source.write_bytes(b"not an image")
    monkeypatch.setattr(previews, "MAX_INPUT_BYTES", 8, raising=False)

    def unexpected_decode(*_args):
        pytest.fail("oversized input reached the image decoder")

    monkeypatch.setattr(previews, "_encode_jpeg", unexpected_decode)

    assert previews.generate_preview(source, tmp_path / "cache", "photo") is None
    assert not list((tmp_path / "cache").rglob("*.jpg"))


def test_oversized_preview_output_is_not_cached(tmp_path: Path, monkeypatch):
    source = tmp_path / "photo.jpg"
    _make_photo(source, (40, 80, 120))
    monkeypatch.setattr(previews, "MAX_OUTPUT_BYTES", 1, raising=False)

    assert previews.generate_preview(source, tmp_path / "cache", "photo") is None
    assert not list((tmp_path / "cache").rglob("*.jpg"))
