from __future__ import annotations

import hashlib
import os
import shutil
import subprocess
import tempfile
import threading
from pathlib import Path

from PIL import Image, ImageOps


PREVIEW_VERSION = "v2"
MAX_DIMENSION = 480
MAX_DECODED_IMAGE_BYTES_PER_JOB = 80_000_000
MAX_ACTIVE_DECODED_IMAGE_BYTES = 160_000_000
MAX_CONCURRENT_JOBS = MAX_ACTIVE_DECODED_IMAGE_BYTES // MAX_DECODED_IMAGE_BYTES_PER_JOB
MAX_PHOTO_PIXELS = min(20_000_000, MAX_DECODED_IMAGE_BYTES_PER_JOB // 4)
MAX_INPUT_BYTES = 1024 * 1024 * 1024
MAX_OUTPUT_BYTES = 4 * 1024 * 1024
MAX_CACHE_BYTES = 256 * 1024 * 1024
HASH_CHUNK_SIZE = 1024 * 1024
FFMPEG_TIMEOUT_SECONDS = 8
FFMPEG_THREADS = 1
JPEG_QUALITY = 82

_PREVIEW_FORMATS = {"photo": "photo-jpeg", "video": "video-jpeg"}
_generation_slots = threading.BoundedSemaphore(MAX_CONCURRENT_JOBS)


def generate_preview(source: Path, cache_root: Path, media_type: str) -> Path | None:
    """Return a private, content-addressed JPEG preview or None if unsupported."""
    preview_format = _PREVIEW_FORMATS.get(media_type)
    if preview_format is None:
        return None

    source = Path(source)
    cache_root = Path(cache_root)
    if not source.is_file():
        return None

    try:
        # Hashing and decoder work share the same small process-wide budget.
        with _generation_slots:
            digest = _sha256_file(source)
            if digest is None:
                return None

            destination = cache_root / PREVIEW_VERSION / preview_format / f"{digest}.jpg"
            if _valid_cached_preview(destination):
                os.utime(destination, None)
                _prune_cache(cache_root)
                return destination
            destination.unlink(missing_ok=True)
            destination.parent.mkdir(parents=True, exist_ok=True)
            temp_root = cache_root / ".tmp"
            temp_root.mkdir(parents=True, exist_ok=True)

            with tempfile.TemporaryDirectory(prefix="preview-", dir=temp_root) as temp_dir:
                temp_dir = Path(temp_dir)
                encoded_path = temp_dir / "preview.jpg"
                if media_type == "video":
                    decoded_frame = temp_dir / "frame.jpg"
                    if not _decode_video_frame(source, decoded_frame):
                        return None
                    source_for_encoding = decoded_frame
                else:
                    source_for_encoding = source

                if not _encode_jpeg(source_for_encoding, encoded_path):
                    return None
                if encoded_path.stat().st_size > MAX_OUTPUT_BYTES:
                    return None
                # Both paths are under cache_root, so replacement is atomic on
                # the cache filesystem and readers never see a partial JPEG.
                os.replace(encoded_path, destination)

            if not _valid_cached_preview(destination):
                destination.unlink(missing_ok=True)
                return None
            _prune_cache(cache_root)
            return destination
    except (OSError, ValueError, Image.DecompressionBombError, subprocess.SubprocessError):
        return None


def _sha256_file(source: Path) -> str | None:
    digest = hashlib.sha256()
    try:
        if source.stat().st_size > MAX_INPUT_BYTES:
            return None
        bytes_read = 0
        with source.open("rb") as media:
            while chunk := media.read(HASH_CHUNK_SIZE):
                bytes_read += len(chunk)
                if bytes_read > MAX_INPUT_BYTES:
                    return None
                digest.update(chunk)
    except OSError:
        return None
    return digest.hexdigest()


def _encode_jpeg(source: Path, destination: Path) -> bool:
    try:
        with Image.open(source) as image:
            width, height = image.size
            if (
                width <= 0
                or height <= 0
                or width * height > MAX_PHOTO_PIXELS
                or width * height * 4 > MAX_DECODED_IMAGE_BYTES_PER_JOB
            ):
                return False
            # Resize before color conversion so large images use the bounded
            # source decode buffer plus only small working copies.
            image.thumbnail((MAX_DIMENSION, MAX_DIMENSION), Image.Resampling.LANCZOS)
            oriented = ImageOps.exif_transpose(image)
            oriented.load()
            if oriented.mode in {"RGBA", "LA"} or "transparency" in oriented.info:
                rgba = oriented.convert("RGBA")
                rgb = Image.new("RGB", rgba.size, (255, 255, 255))
                rgb.paste(rgba, mask=rgba.getchannel("A"))
            else:
                rgb = oriented.convert("RGB")
            rgb.save(destination, format="JPEG", quality=JPEG_QUALITY, optimize=False)
        return True
    except (OSError, ValueError, Image.DecompressionBombError):
        return False


def _decode_video_frame(source: Path, destination: Path) -> bool:
    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg:
        return False
    command = [
        ffmpeg,
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-threads",
        str(FFMPEG_THREADS),
        "-filter_threads",
        str(FFMPEG_THREADS),
        "-ss",
        "0.5",
        "-probesize",
        "5000000",
        "-analyzeduration",
        "5000000",
        "-max_pixels",
        str(MAX_PHOTO_PIXELS),
        "-i",
        str(source),
        "-map",
        "0:v:0",
        "-sn",
        "-dn",
        "-frames:v",
        "1",
        "-threads:v",
        str(FFMPEG_THREADS),
        "-map_metadata",
        "-1",
        "-vf",
        f"scale={MAX_DIMENSION}:{MAX_DIMENSION}:force_original_aspect_ratio=decrease",
        "-q:v",
        "5",
        "-fs",
        str(MAX_OUTPUT_BYTES),
        "-y",
        str(destination),
    ]
    try:
        completed = subprocess.run(
            command,
            check=False,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=FFMPEG_TIMEOUT_SECONDS,
            shell=False,
        )
    except (OSError, subprocess.SubprocessError):
        return False
    return (
        completed.returncode == 0
        and destination.is_file()
        and 0 < destination.stat().st_size <= MAX_OUTPUT_BYTES
    )


def _valid_cached_preview(path: Path) -> bool:
    try:
        with Image.open(path) as image:
            valid = (
                image.format == "JPEG"
                and image.width <= MAX_DIMENSION
                and image.height <= MAX_DIMENSION
                and not image.getexif()
                and "exif" not in image.info
            )
            image.verify()
            return valid
    except (OSError, ValueError, Image.DecompressionBombError):
        return False


def _prune_cache(cache_root: Path) -> None:
    files: list[tuple[int, int, Path]] = []
    total_bytes = 0
    for version_dir in cache_root.glob("v*"):
        try:
            if version_dir.is_symlink() or not version_dir.is_dir():
                continue
            for cache_dir in version_dir.iterdir():
                if cache_dir.is_symlink() or not cache_dir.is_dir():
                    continue
                for path in cache_dir.glob("*.jpg"):
                    if path.is_symlink() or not path.is_file():
                        continue
                    try:
                        info = path.stat()
                    except OSError:
                        continue
                    files.append((info.st_atime_ns, info.st_size, path))
                    total_bytes += info.st_size
        except OSError:
            continue

    for _atime, size, path in sorted(files):
        if total_bytes <= MAX_CACHE_BYTES:
            break
        try:
            path.unlink()
            total_bytes -= size
        except OSError:
            continue
