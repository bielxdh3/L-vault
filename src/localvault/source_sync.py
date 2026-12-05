from __future__ import annotations

from pathlib import Path
from typing import Iterable

from . import db
from .config import VaultPaths, load_config
from .reports import RunReport
from .utils import copy_preserve, guess_mime, media_kind, sha256_file, unique_path


def sync_sources(p: VaultPaths, report: RunReport, dry_run: bool = False) -> RunReport:
    if not dry_run:
        report._import_manifest_enabled = True
    cfg = load_config(p.root).get("source_sync", {})
    if not cfg.get("enabled", True):
        report.warn("Source sync is disabled.")
        return report
    with db.connect(p.db) as conn:
        for source in _paths(cfg.get("google_takeout_sources", [])):
            _copy_filtered(conn, source, p.google_takeout_inbox, report, dry_run, "source_sync_google_takeout", _is_takeout)
    return report


def _paths(values: Iterable[str]) -> list[Path]:
    return [Path(v).expanduser() for v in values if str(v).strip()]


def _copy_filtered(conn, source: Path, dest_dir: Path, report: RunReport, dry_run: bool, source_name: str, predicate) -> None:
    if not source.exists():
        report.warn(f"Source folder not found: {source}")
        return
    for file_path in source.rglob("*"):
        if not file_path.is_file() or not predicate(file_path):
            continue
        try:
            digest = sha256_file(file_path)
            if conn.execute("SELECT id FROM files WHERE sha256=? AND source=?", (digest, source_name)).fetchone():
                report.skipped_duplicates += 1
                continue
            dest = unique_path(dest_dir / file_path.name)
            size = copy_preserve(file_path, dest, dry_run=dry_run)
            if not dry_run:
                db.upsert_file(conn, sha256=digest, path=dest, original_path=file_path, media_type=media_kind(dest), mime_type=guess_mime(dest), size=size, source=source_name, run_id=report.run_id)
            report.imported_count += 1
            report.storage_added += size
        except Exception as exc:
            report.error(file_path, str(exc))


def _is_takeout(path: Path) -> bool:
    name = path.name.lower()
    return path.suffix.lower() == ".zip" and ("takeout" in name or "gmail" in name)
