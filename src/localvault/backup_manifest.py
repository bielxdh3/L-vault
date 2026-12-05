"""Version 1 evidence for a fully verified daily backup, not a restore catalog."""

from __future__ import annotations

import hashlib
import json
import os
import re
import sqlite3
from contextlib import closing
from pathlib import Path
from typing import NamedTuple

from .manifest_file import open_regular_nofollow

_SCHEMA_V1 = 1


class ManifestObject(NamedTuple):
    id: int
    size: int
    sha256: str


# Private, in-memory membership proof; never serialize the host paths.
CatalogIdentity = tuple[int, str, str, str | None, int]


def catalog_snapshot(conn: sqlite3.Connection) -> list[CatalogIdentity]:
    return [tuple(row) for row in conn.execute("SELECT id,path,sha256,source,size FROM files ORDER BY id")]


def canonical_json(value: object) -> str:
    return json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(",", ":"))


def _digest(payload: str) -> str:
    return hashlib.sha256(payload.encode("utf-8")).hexdigest()


def _sha256(value: object) -> bool:
    return isinstance(value, str) and re.fullmatch(r"[a-f0-9]{64}", value) is not None


def seal_manifest(
    conn: sqlite3.Connection, run_id: int, started_at: str, finished_at: str,
    objects: list[ManifestObject],
) -> None:
    payload = canonical_json({
        "schema_version": _SCHEMA_V1,
        "operation_id": run_id,
        "operation": "daily_backup",
        "started_at": started_at,
        "finished_at": finished_at,
        "objects": [
            {"id": item.id, "logical_path": f"objects/{item.id}", "size": item.size, "sha256": item.sha256}
            for item in sorted(objects)
        ],
    })
    conn.execute("INSERT INTO backup_manifests (run_id,payload,sha256) VALUES (?,?,?)",
                 (run_id, payload, _digest(payload)))


def observe_object(root: Path, path: Path, object_id: int, source: str | None) -> ManifestObject:
    # The path comes from the local catalog, never from the manifest. Reject
    # links and out-of-vault paths before opening any file.
    storage = root / "vault"
    if source == "source_sync_google_takeout":
        storage = root / "inbox" / "google_takeout"
    root = storage.absolute()
    target = path.absolute()
    relative = target.relative_to(root)
    if not relative.parts or ".." in relative.parts:
        raise ValueError("unsafe object path")
    with open_regular_nofollow(target) as handle:
        before = os.fstat(handle.fileno())
        digest = hashlib.file_digest(handle, "sha256").hexdigest()
        after = os.fstat(handle.fileno())
    if (before.st_size, before.st_mtime_ns) != (after.st_size, after.st_mtime_ns):
        raise ValueError("object changed during verification")
    return ManifestObject(object_id, after.st_size, digest)


def _entries(payload: str, run_id: int) -> list[ManifestObject]:
    data = json.loads(payload)
    if not isinstance(data, dict):
        raise ValueError("invalid_manifest")
    if type(data.get("schema_version")) is not int or data["schema_version"] != _SCHEMA_V1:
        raise ValueError("unsupported_manifest_version")
    if (
        set(data) != {"schema_version", "operation_id", "operation", "started_at", "finished_at", "objects"}
        or data["operation"] != "daily_backup"
        or type(data["operation_id"]) is not int or data["operation_id"] != run_id
        or not isinstance(data["started_at"], str) or not isinstance(data["finished_at"], str)
        or not isinstance(data["objects"], list)
        or canonical_json(data) != payload
    ):
        raise ValueError("invalid_manifest")
    entries = []
    previous = 0
    for obj in data["objects"]:
        if (
            not isinstance(obj, dict) or set(obj) != {"id", "logical_path", "size", "sha256"}
            or type(obj["id"]) is not int or obj["id"] <= previous
            or obj["logical_path"] != f"objects/{obj['id']}"
            or type(obj["size"]) is not int or obj["size"] < 0 or not _sha256(obj["sha256"])
        ):
            raise ValueError("invalid_manifest")
        entries.append(ManifestObject(obj["id"], obj["size"], obj["sha256"]))
        previous = obj["id"]
    return entries


def _read_seal(conn: sqlite3.Connection, run_id: int) -> tuple[str, str] | None:
    return conn.execute(
        """SELECT m.payload,m.sha256 FROM backup_manifests m JOIN backup_runs r ON r.id=m.run_id
           WHERE m.run_id=? AND r.status='ok' AND r.mode='daily_backup'""", (run_id,),
    ).fetchone()


def manifest_object_ids(database: Path, run_id: int, expected_sha256: str) -> set[int]:
    """Read object IDs from the exact successful daily-backup seal."""
    if not _sha256(expected_sha256):
        raise ValueError("invalid_expected_sha256")
    uri = database.absolute().as_uri() + "?mode=ro"
    try:
        with closing(sqlite3.connect(uri, uri=True)) as conn:
            row = _read_seal(conn, run_id)
    except sqlite3.Error as exc:
        raise ValueError("catalog_unavailable") from exc
    if row is None:
        raise ValueError("manifest_not_found")
    payload, digest = row
    if not isinstance(payload, str) or _digest(payload) != digest or digest != expected_sha256:
        raise ValueError("manifest_digest_mismatch")
    return {item.id for item in _entries(payload, run_id)}


def _recorded_files(conn: sqlite3.Connection, ids: set[int]) -> dict[int, tuple[str, str, str | None, int]]:
    if not ids:
        return {}
    return {file_id: (path, digest, source, size)
            for file_id, path, digest, source, size in conn.execute("SELECT id,path,sha256,source,size FROM files")
            if file_id in ids}


def verify_manifest(database: Path, root: Path, run_id: int, expected_sha256: str | None = None) -> dict:
    def error(reason: str) -> dict:
        return {"run_id": run_id, "status": "failed", "error": reason}

    pin = expected_sha256.lower() if expected_sha256 is not None else None
    if pin is not None and not _sha256(pin):
        return error("invalid_expected_sha256")
    uri = database.absolute().as_uri() + "?mode=ro"
    try:
        with closing(sqlite3.connect(uri, uri=True)) as conn:
            conn.execute("BEGIN")
            row = _read_seal(conn, run_id)
            if row is None:
                return error("manifest_not_found")
            payload, digest = row
            if not isinstance(payload, str) or _digest(payload) != digest or (pin is not None and pin != digest):
                return error("manifest_digest_mismatch")
            try:
                entries = _entries(payload, run_id)
            except (ValueError, RecursionError) as exc:
                return error("unsupported_manifest_version" if str(exc) == "unsupported_manifest_version" else "invalid_manifest")
            ids = {item.id for item in entries}
            files = _recorded_files(conn, ids)
    except sqlite3.Error:
        return error("catalog_unavailable")

    mismatches = []
    for item in entries:
        record = files.get(item.id)
        if record is None:
            reason = "catalog_object_missing"
        elif record[1] != item.sha256:
            reason = "catalog_sha256_mismatch"
        elif type(record[3]) is not int or record[3] != item.size:
            reason = "catalog_size_mismatch"
        else:
            try:
                path, _, source, _ = record
                actual = observe_object(root, Path(path), item.id, source)
            except FileNotFoundError:
                reason = "missing"
            except (OSError, ValueError, TypeError):
                reason = "unsafe_or_unreadable"
            else:
                reason = ("size_mismatch" if actual.size != item.size else
                          "sha256_mismatch" if actual.sha256 != item.sha256 else None)
        if reason is not None:
            mismatches.append({"id": item.id, "reason": reason})

    if not mismatches:
        # Compare a fresh snapshot before returning success, without holding a
        # database read transaction open throughout potentially long file I/O.
        try:
            with closing(sqlite3.connect(uri, uri=True)) as conn:
                conn.execute("BEGIN")
                if _read_seal(conn, run_id) != row:
                    return error("manifest_changed_during_verification")
                if _recorded_files(conn, ids) != files:
                    return error("catalog_changed_during_verification")
        except sqlite3.Error:
            return error("catalog_unavailable")

    return {"run_id": run_id, "schema_version": _SCHEMA_V1,
            "status": "failed" if mismatches else "ok", "sha256": digest,
            "objects": len(entries), "mismatches": mismatches}
