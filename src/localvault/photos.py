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
from .vault_index import safe_vault_path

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


def scan_existing_media(
    p: VaultPaths, report: RunReport, dry_run: bool = False, missing_roots: tuple[Path, ...] = (),
) -> RunReport:
    with db.connect(p.db) as conn:
        seen_media: set[Path] = set()
        digest_cache: dict[Path, str] = {}
        complete = True
        for root in (p.photos, p.videos):
            if root in missing_roots or root.is_symlink() or root.is_junction() or not root.is_dir():
                report.error(root, "Media root is unavailable; missing-file reconciliation was skipped.")
                complete = False
                continue

            def on_walk_error(error: OSError) -> None:
                nonlocal complete
                complete = False
                report.error(error.filename or root, str(error))

            for directory, directories, filenames in os.walk(root, onerror=on_walk_error):
                directories[:] = [
                    name for name in directories
                    if not (Path(directory) / name).is_symlink() and not (Path(directory) / name).is_junction()
                ]
                directories.sort()
                filenames.sort()
                paths = []
                for name in filenames:
                    path = Path(directory) / name
                    try:
                        if path.is_symlink() or not path.is_file():
                            continue
                    except OSError as exc:
                        report.error(path, str(exc))
                        complete = False
                        continue
                    paths.append(path)

                media_paths = [path for path in paths if path.suffix.lower() in PHOTO_EXTS | VIDEO_EXTS]
                matches = match_takeout_sidecars(media_paths, [path for path in paths if path.suffix.lower() == ".json"])
                for path in paths:
                    if dry_run:
                        report.imported_count += 1
                        continue
                    match = matches.get(path)
                    try:
                        if _index_scanned_file(conn, path, root, match, digest_cache):
                            seen_media.add(path)
                        conn.commit()
                        report.imported_count += 1
                        if match and match.ambiguous:
                            report.warn(f"Ambiguous Takeout metadata sidecar for {path.name}; sidecar metadata was skipped.")
                    except Exception as exc:
                        conn.rollback()
                        complete = False
                        report.error(path, str(exc))

        if complete and not dry_run:
            _mark_missing_media_unavailable(conn, (p.photos, p.videos), seen_media)
            conn.commit()
    return report


def _index_scanned_file(
    conn, path: Path, root: Path, sidecar_match: SidecarMatch | None, digest_cache: dict[Path, str],
) -> bool:
    stat = path.stat()
    modified = datetime.fromtimestamp(stat.st_mtime, timezone.utc).isoformat()
    size = int(stat.st_size)
    digest = digest_cache.get(path)
    if digest is None:
        digest = digest_cache[path] = sha256_file(path)
    mime_type = guess_mime(path)
    file_row = conn.execute("SELECT sha256,size,mime_type,modified_at FROM files WHERE path=?", (str(path),)).fetchone()
    if file_row is None:
        db.upsert_file(
            conn, sha256=digest, path=path, media_type="media", mime_type=mime_type,
            size=size, modified_at=modified, source="scan-media",
        )
    elif (file_row["sha256"], file_row["size"], file_row["mime_type"], file_row["modified_at"]) != (
        digest, size, mime_type, modified,
    ):
        conn.execute(
            """UPDATE files SET sha256=?,media_type=COALESCE(media_type,'media'),mime_type=?,size=?,modified_at=?
               WHERE path=?""",
            (digest, mime_type, size, modified, str(path)),
        )

    if path.suffix.lower() not in PHOTO_EXTS | VIDEO_EXTS:
        return False

    sidecar = sidecar_match.path if sidecar_match and not sidecar_match.ambiguous else None
    sidecar_digest = digest_cache.get(sidecar) if sidecar else None
    if sidecar and sidecar_digest is None:
        sidecar_digest = digest_cache[sidecar] = sha256_file(sidecar)
    row = conn.execute("SELECT * FROM photo_items WHERE path=?", (str(path),)).fetchone()
    content_changed = row is None or row["sha256"] != digest or row["sidecar_sha256"] != sidecar_digest
    mtime_ns = int(stat.st_mtime_ns)
    association_changed = row is None or row["sidecar_path"] != (str(sidecar) if sidecar else None)
    changed = (
        content_changed or association_changed or row["mtime_ns"] != mtime_ns
        or not row["is_available"]
    ) if row is not None else True
    if not changed:
        return True

    if content_changed:
        metadata = extract_photo_metadata(path, sidecar)
        values = (
            metadata.capture_time, metadata.capture_time_source, int(metadata.capture_time_conflict),
            metadata.takeout_creation_time, metadata.exif_date, metadata.google_metadata_date,
            metadata.camera, metadata.location, metadata.width, metadata.height,
        )
    else:
        values = tuple(row[key] for key in (
            "capture_time", "capture_time_source", "capture_time_conflict", "takeout_creation_time",
            "exif_date", "google_metadata_date", "camera", "location", "width", "height",
        ))

    capture_time, capture_source, conflict, takeout_creation, exif_date, google_date, camera, location, width, height = values
    creation_date = (capture_time or modified) if content_changed else row["creation_date"]
    kind = "video" if path.suffix.lower() in VIDEO_EXTS else "photo"
    original_path = row["original_path"] if row is not None else str(path)
    album = row["album"] if row is not None else _album(path, root)
    conn.execute(
        """INSERT INTO photo_items (
            filename,path,sidecar_path,original_path,creation_date,exif_date,google_metadata_date,
            file_size,mime_type,sha256,width,height,album,media_type,capture_time,capture_time_source,
            capture_time_conflict,takeout_creation_time,camera,location,sidecar_sha256,mtime_ns,is_available
        ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,1)
        ON CONFLICT(path) DO UPDATE SET
            filename=excluded.filename,sidecar_path=excluded.sidecar_path,original_path=excluded.original_path,
            creation_date=excluded.creation_date,exif_date=excluded.exif_date,
            google_metadata_date=excluded.google_metadata_date,file_size=excluded.file_size,
            mime_type=excluded.mime_type,sha256=excluded.sha256,width=excluded.width,height=excluded.height,
            album=excluded.album,media_type=excluded.media_type,capture_time=excluded.capture_time,
            capture_time_source=excluded.capture_time_source,capture_time_conflict=excluded.capture_time_conflict,
            takeout_creation_time=excluded.takeout_creation_time,camera=excluded.camera,location=excluded.location,
            sidecar_sha256=excluded.sidecar_sha256,mtime_ns=excluded.mtime_ns,is_available=1""",
        (
            path.name, str(path), str(sidecar) if sidecar else None, original_path, creation_date,
            exif_date, google_date, size, mime_type, digest, width, height, album, kind,
            capture_time, capture_source, conflict, takeout_creation, camera, location, sidecar_digest,
            mtime_ns,
        ),
    )
    return True


def _mark_missing_media_unavailable(conn, roots: tuple[Path, ...], seen_media: set[Path]) -> None:
    rows = conn.execute("SELECT path FROM photo_items WHERE is_available=1").fetchall()
    for row in rows:
        indexed_path = Path(row["path"])
        if indexed_path not in seen_media and any(indexed_path.is_relative_to(root) for root in roots):
            conn.execute("UPDATE photo_items SET is_available=0 WHERE path=?", (str(indexed_path),))


def _import_media(conn, p: VaultPaths, media: Path, root: Path, report: RunReport, dry_run: bool, source: str,
                  preserve_folders: bool = False, sidecar_match: SidecarMatch | None = None) -> None:
    digest = sha256_file(media)
    existing = conn.execute(
        "SELECT id,path,is_available FROM photo_items WHERE sha256=? ORDER BY id", (digest,),
    ).fetchall()
    present = next((row for row in existing if Path(row["path"]).is_file()), None)
    if present:
        if not dry_run and not present["is_available"]:
            conn.execute("UPDATE photo_items SET is_available=1 WHERE id=?", (present["id"],))
        report.skipped_duplicates += 1
        return
    missing = next((row for row in existing if not Path(row["path"]).is_file()), None)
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
    if missing:
        dest = safe_vault_path(p.root, str(missing["path"]), require_vault=True)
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
        if missing:
            conn.execute(
                "UPDATE photo_items SET is_available=1,sidecar_path=COALESCE(?,sidecar_path) WHERE id=?",
                (str(sidecar_dest) if sidecar_dest else None, missing["id"]),
            )
        else:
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
