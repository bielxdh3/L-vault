from __future__ import annotations

from pathlib import Path
from typing import Callable

from . import db
from .backup_manifest import ManifestObject, catalog_snapshot, observe_object
from .config import VaultPaths
from .replica import (
    MANIFEST_NAME,
    clear_replica_verification,
    configured_destination,
    persist_replica_verification,
    verify_replica_manifest,
)
from .reports import RunReport
from .utils import sha256_file


def verify_vault(
    p: VaultPaths,
    report: RunReport,
    dry_run: bool = False,
    sample_limit: int | None = None,
    *,
    hash_file: Callable[[Path], str] = sha256_file,
    capture_manifest: bool = False,
) -> RunReport:
    if capture_manifest and (dry_run or sample_limit is not None):
        raise ValueError("manifest capture requires full verification")
    destination = configured_destination(p)
    verification_root = None if dry_run or sample_limit is not None else (
        destination
        if destination is not None and not capture_manifest and (destination / MANIFEST_NAME).is_file()
        else p.root if (p.root / MANIFEST_NAME).is_file() else None
    )
    if verification_root is not None:
        cache_evidence = destination is not None and verification_root.resolve(strict=False) == destination.resolve(strict=False)
        if cache_evidence:
            try:
                clear_replica_verification(p)
            except (OSError, ValueError):
                report.warn("Could not clear cached replica verification evidence.")
        evidence = verify_replica_manifest(verification_root)
        if cache_evidence and evidence["status"] != "invalid":
            try:
                persist_replica_verification(p, verification_root, evidence)
            except (OSError, ValueError):
                report.warn("Could not persist cached replica verification evidence.")
        report.manifest_evidence = evidence
        for mismatch in evidence["mismatches"]:
            path = mismatch.get("path", MANIFEST_NAME)
            details = ", ".join(f"{key}={mismatch[key]}" for key in ("expected", "actual") if key in mismatch)
            report.error(path, f"Replica manifest {mismatch['code']}" + (f": {details}" if details else ""))
        if not capture_manifest and verification_root.resolve(strict=False) == p.root.resolve(strict=False):
            report.imported_count = int(evidence["checked_count"])
            return report
    objects: list[ManifestObject] = []
    checked = 0
    with db.connect(p.db) as conn:
        rows = catalog_snapshot(conn)
        for file_id, raw_path, expected_hash, source, expected_size in rows:
            if sample_limit and checked >= sample_limit:
                break
            path = Path(raw_path)
            if capture_manifest:
                logical_id = f"objects/{file_id}"
                try:
                    item = observe_object(p.root, path, file_id, source)
                except (OSError, ValueError):
                    report.error(logical_id, "Catalog object missing, unsafe, or unreadable")
                    continue
                if item.sha256 != expected_hash:
                    report.error(logical_id, "SHA-256 mismatch")
                    continue
                if type(expected_size) is not int or item.size != expected_size:
                    report.error(logical_id, "Catalog size mismatch")
                    continue
                objects.append(item)
                checked += 1
                continue
            if not path.exists():
                report.error(path, "Indexed file is missing")
                continue
            if hash_file(path) != expected_hash:
                report.error(path, "SHA-256 mismatch")
                continue
            checked += 1
    report.imported_count = checked
    if capture_manifest and not report.failed_count:
        report._manifest_objects = objects
        report._manifest_catalog = rows
    return report
