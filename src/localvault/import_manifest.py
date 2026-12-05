from __future__ import annotations

import hashlib
import json
import sqlite3
from typing import Any


SCHEMA_VERSION = 1


def build_import_manifest(conn: sqlite3.Connection, run_id: int) -> tuple[str, str]:
    run = conn.execute(
        """SELECT id,source,mode,started_at,finished_at,status,imported_count,
        skipped_duplicates,failed_count FROM backup_runs WHERE id=?""",
        (run_id,),
    ).fetchone()
    if run is None:
        raise ValueError("import run not found")
    objects = conn.execute(
        """SELECT file_id,sha256,size,source_type FROM import_run_objects
        WHERE run_id=? ORDER BY file_id""",
        (run_id,),
    ).fetchall()
    status = "completed" if run["status"] == "ok" else "incomplete"
    manifest = {
        "schema_version": SCHEMA_VERSION,
        "operation_id": int(run["id"]),
        "operation": "import",
        "source": run["source"],
        "mode": run["mode"],
        "started_at": run["started_at"],
        "finished_at": run["finished_at"],
        "status": status,
        "run_status": run["status"],
        "counts": {
            "captured_objects": len(objects),
            "imported_items": int(run["imported_count"]),
            "skipped_duplicates": int(run["skipped_duplicates"]),
            "failed_items": int(run["failed_count"]),
        },
        "objects": [
            {
                "id": int(item["file_id"]),
                "logical_path": f"objects/{item['file_id']}",
                "size": int(item["size"]),
                "sha256": item["sha256"],
                "source_type": item["source_type"],
            }
            for item in objects
        ],
    }
    payload = json.dumps(manifest, ensure_ascii=True, sort_keys=True, separators=(",", ":"))
    digest = hashlib.sha256(payload.encode("utf-8")).hexdigest()
    return payload, digest


def store_import_manifest(conn: sqlite3.Connection, run_id: int) -> dict[str, Any]:
    payload, digest = build_import_manifest(conn, run_id)
    conn.execute(
        "INSERT INTO import_manifests (run_id,payload,sha256) VALUES (?,?,?)",
        (run_id, payload, digest),
    )
    manifest = json.loads(payload)
    return {
        "run_id": run_id,
        "schema_version": SCHEMA_VERSION,
        "status": manifest["status"],
        "sha256": digest,
        "captured_objects": manifest["counts"]["captured_objects"],
    }
