from __future__ import annotations

import os
from datetime import datetime, timezone
from pathlib import Path
from collections.abc import Iterable

from . import db
from .config import VaultPaths
from .email_names import sanitize_filename_component
from .extract import safe_extract_zip, safe_zip_infos, safe_zip_member_name
from .photo_metadata import SidecarMatch, extract_photo_metadata, match_takeout_sidecar, match_takeout_sidecars
from .reports import RunReport
from .utils import copy_preserve, guess_mime, sha256_file, unique_path

PHOTO_EXTS = {".jpg", ".jpeg", ".png", ".gif", ".webp", ".heic", ".tif", ".tiff", ".bmp"}
VIDEO_EXTS = {".mp4", ".mov", ".avi", ".mkv", ".webm", ".3gp", ".m4v"}


def ingest_photos_takeout(p: VaultPaths, report: RunReport, dry_run: bool = False, zip_paths: Iterable[Path] | None = None) -> RunReport:
    if not dry_run:
        report._import_manifest_enabled = True
    extracted_root = p.manual_imports_inbox / "extracted_google_takeout"
    roots = []
    selected_zips = sorted(zip_paths) if zip_paths is not None else sorted(p.google_takeout_inbox.glob("*.zip"))
    for zip_path in selected_zips:
        try:
            if dry_run:
                _dry_run_photos_zip(zip_path, report)
            else:
                roots.append(safe_extract_zip(zip_path, extracted_root, dry_run=dry_run))
        except Exception as exc:
            report.error(zip_path, str(exc))
    roots.extend([x for x in p.google_takeout_inbox.iterdir() if x.is_dir()])
    with db.connect(p.db) as conn:
        for root in roots:
            for directory, directories, filenames in os.walk(root):
                directories.sort()
                files = sorted(Path(directory) / name for name in filenames)
                media_paths = [path for path in files if path.suffix.lower() in PHOTO_EXTS | VIDEO_EXTS]
                sidecars = [path for path in files if path.suffix.lower() == ".json"]
                sidecar_matches = match_takeout_sidecars(media_paths, sidecars)
                for media in media_paths:
                    try:
                        _import_media(
                            conn, p, media, root, report, dry_run, source="photos_takeout",
                            sidecar_match=sidecar_matches[media],
                        )
                    except Exception as exc:
                        report.error(media, str(exc))
    return report


def _dry_run_photos_zip(zip_path: Path, report: RunReport) -> None:
    for info in safe_zip_infos(zip_path):
        if info.is_dir():
            continue
        name = safe_zip_member_name(info.filename)
        if Path(name).suffix.lower() in PHOTO_EXTS | VIDEO_EXTS:
            report.imported_count += 1
            report.storage_added += int(info.file_size or 0)


def scan_existing_media(p: VaultPaths, report: RunReport, dry_run: bool = False) -> RunReport:
    with db.connect(p.db) as conn:
        for root in (p.photos, p.videos):
            for path in root.rglob("*"):
                if path.is_file():
                    digest = sha256_file(path)
                    if not dry_run:
                        db.upsert_file(conn, sha256=digest, path=path, media_type="media", mime_type=guess_mime(path), size=path.stat().st_size, source="scan-media")
                    report.imported_count += 1
    return report


def _import_media(conn, p: VaultPaths, media: Path, root: Path, report: RunReport, dry_run: bool, source: str,
                  preserve_folders: bool = False, sidecar_match: SidecarMatch | None = None) -> None:
    digest = sha256_file(media)
    existing = conn.execute("SELECT path FROM photo_items WHERE sha256=? ORDER BY id LIMIT 1", (digest,)).fetchone()
    if existing:
        report.skipped_duplicates += 1
        return
    sidecar_match = sidecar_match or match_takeout_sidecar(media)
    if sidecar_match.ambiguous:
        report.warn(f"Ambiguous Takeout metadata sidecar for {media.name}; sidecar metadata was skipped.")
    sidecar = sidecar_match.path
    metadata = extract_photo_metadata(media, sidecar)
    created = metadata.capture_time or datetime.fromtimestamp(media.stat().st_mtime, timezone.utc).isoformat()
    year, month = _year_month(created)
    kind = "video" if media.suffix.lower() in VIDEO_EXTS else "photo"
    base = p.videos if kind == "video" else p.photos
    if preserve_folders:
        for part in _folder_parts(media, root):
            base = base / part
    dest = unique_path(base / year / month / media.name)
    size = copy_preserve(media, dest, dry_run=dry_run)
    if not dry_run and sha256_file(dest) != digest:
        dest.unlink(missing_ok=True)
        raise ValueError("Copied file failed SHA-256 verification.")
    sidecar_dest = None
    if sidecar:
        sidecar_dest = unique_path(dest.with_name(dest.name + ".json"))
        copy_preserve(sidecar, sidecar_dest, dry_run=dry_run)
    if not dry_run:
        db.upsert_file(conn, sha256=digest, path=dest, original_path=media, media_type=kind, mime_type=guess_mime(dest), size=size, source=source, run_id=report.run_id)
        conn.execute("""INSERT OR IGNORE INTO photo_items
        (filename,path,sidecar_path,original_path,creation_date,exif_date,google_metadata_date,file_size,mime_type,sha256,width,height,album,media_type,
        capture_time,capture_time_source,capture_time_conflict,takeout_creation_time,camera,location)
        VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",
        (dest.name, str(dest), str(sidecar_dest) if sidecar_dest else None, str(media), created,
         metadata.exif_date, metadata.google_metadata_date, size, guess_mime(dest), digest,
         metadata.width, metadata.height, _album(media, root), kind,
         metadata.capture_time, metadata.capture_time_source, int(metadata.capture_time_conflict),
         metadata.takeout_creation_time, metadata.camera, metadata.location))
    report.imported_count += 1
    report.storage_added += size


def _sidecar(path: Path) -> Path | None:
    return match_takeout_sidecar(path).path


def _google_date(meta: dict) -> str | None:
    val = meta.get("photoTakenTime")
    if not isinstance(val, dict) or not val.get("timestamp"):
        return None
    try:
        return datetime.fromtimestamp(float(val["timestamp"]), timezone.utc).isoformat(timespec="seconds")
    except (TypeError, ValueError, OverflowError, OSError):
        return None


def _image_meta(path: Path) -> tuple[str | None, int | None, int | None]:
    metadata = extract_photo_metadata(path, None)
    return metadata.exif_date, metadata.width, metadata.height


def _year_month(text: str | None) -> tuple[str, str]:
    try:
        d = datetime.fromisoformat((text or "").replace("Z", "+00:00"))
        return f"{d.year:04d}", f"{d.month:02d}"
    except Exception:
        return "unknown", "unknown"


def _album(path: Path, root: Path) -> str | None:
    try:
        rel = path.relative_to(root)
        return rel.parts[-2] if len(rel.parts) >= 2 else None
    except Exception:
        return None


def _folder_parts(path: Path, root: Path) -> list[str]:
    try:
        rel_parent = path.relative_to(root).parent
        raw_parts = list(rel_parent.parts)
    except Exception:
        raw_parts = []
    if not raw_parts or raw_parts == ["."]:
        raw_parts = [root.name]
    return [sanitize_filename_component(part, "pasta", max_length=48) for part in raw_parts[-3:]]
