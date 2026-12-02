from __future__ import annotations

import json
import logging
from dataclasses import dataclass, field, fields
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any

from . import db
from .backup_manifest import CatalogIdentity, ManifestObject, catalog_snapshot, seal_manifest
from .import_manifest import store_import_manifest
from .utils import utc_now, write_json


@dataclass
class RunReport:
    source: str
    mode: str
    started_at: str = field(default_factory=utc_now)
    finished_at: str | None = None
    status: str = "running"
    imported_count: int = 0
    skipped_duplicates: int = 0
    failed_count: int = 0
    storage_added: int = 0
    warnings: list[str] = field(default_factory=list)
    errors: list[dict[str, str]] = field(default_factory=list)
    report_path: str | None = None
    run_id: int | None = None
    manifest_evidence: dict[str, Any] | None = None
    import_manifest_evidence: dict[str, Any] | None = None
    _import_manifest_enabled: bool = field(default=False, init=False, repr=False)
    _manifest_objects: list[ManifestObject] | None = field(default=None, init=False, repr=False)
    _manifest_catalog: list[CatalogIdentity] | None = field(default=None, init=False, repr=False)

    def warn(self, message: str) -> None:
        self.warnings.append(message)
        logging.warning(message)

    def error(self, item_path: Path | str, message: str) -> None:
        self.failed_count += 1
        self.errors.append({"item_path": str(item_path), "error": message})
        logging.error("%s: %s", item_path, message)


def start_run(database: Path, report: RunReport) -> RunReport:
    with db.connect(database) as conn:
        cur = conn.execute("INSERT INTO backup_runs (source,mode,started_at,status) VALUES (?,?,?,?)",
                           (report.source, report.mode, report.started_at, report.status))
        report.run_id = int(cur.lastrowid)
    return report


def finish_run(database: Path, reports_dir: Path, report: RunReport, status: str = "ok") -> RunReport:
    report.finished_at = utc_now()
    report.status = "warning" if status == "ok" and (report.warnings or report.failed_count) else status
    name = f"{report.started_at.replace(':','').replace('+','Z')}_{report.source}_{report.mode}.json"
    path = reports_dir / name
    report.report_path = str(path)
    def write_report() -> None:
        write_json(path, {item.name: getattr(report, item.name) for item in fields(report)
                          if not item.name.startswith("_")})

    candidate = report.mode == "daily_backup" and report.status == "ok" and report._manifest_objects is not None
    capture_import = report._import_manifest_enabled and report.run_id is not None
    write_after_database = candidate or capture_import
    if not write_after_database:
        write_report()
    with db.connect(database) as conn:
        if candidate:
            conn.execute("BEGIN IMMEDIATE")
            if catalog_snapshot(conn) != report._manifest_catalog:
                report.warn("Catalog changed during full verification; backup manifest not sealed.")
                report.status = "warning"
        conn.execute(
            """UPDATE backup_runs SET finished_at=?,status=?,imported_count=?,skipped_duplicates=?,
            failed_count=?,storage_added=?,warnings=?,report_path=? WHERE id=?""",
            (report.finished_at, report.status, report.imported_count, report.skipped_duplicates,
             report.failed_count, report.storage_added, json.dumps(report.warnings, ensure_ascii=False),
             report.report_path, report.run_id),
        )
        for err in report.errors:
            conn.execute("INSERT INTO import_errors (run_id,source,item_path,error) VALUES (?,?,?,?)",
                         (report.run_id, report.source, err["item_path"], err["error"]))
        if candidate and report.status == "ok":
            assert report.run_id is not None and report._manifest_objects is not None
            seal_manifest(conn, report.run_id, report.started_at, report.finished_at, report._manifest_objects)
        if capture_import:
            assert report.run_id is not None
            report.import_manifest_evidence = store_import_manifest(conn, report.run_id)
        if write_after_database:
            write_report()
    return report


def mark_stale_running_runs(database: Path, older_than_hours: int = 12, status: str = "interrupted") -> int:
    cutoff = datetime.now(timezone.utc) - timedelta(hours=older_than_hours)
    updated = 0
    with db.connect(database) as conn:
        rows = conn.execute("SELECT id,started_at FROM backup_runs WHERE status='running'").fetchall()
        for row in rows:
            started = _parse_datetime(row["started_at"])
            if started is None or started <= cutoff:
                conn.execute(
                    "UPDATE backup_runs SET status=?,finished_at=?,warnings=? WHERE id=?",
                    (status, datetime.now(timezone.utc).isoformat(timespec="seconds"), json.dumps(["Run interrupted or stale."], ensure_ascii=False), row["id"]),
                )
                updated += 1
    return updated


def _parse_datetime(value: Any) -> datetime | None:
    if not value:
        return None
    try:
        parsed = datetime.fromisoformat(str(value).replace("Z", "+00:00"))
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return parsed.astimezone(timezone.utc)
