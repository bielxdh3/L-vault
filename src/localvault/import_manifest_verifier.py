from __future__ import annotations

import hashlib
import json
import re
from collections.abc import Mapping
from typing import Any


_SCHEMA_V1_FIELDS = {
    "schema_version",
    "operation_id",
    "operation",
    "source",
    "mode",
    "started_at",
    "finished_at",
    "status",
    "run_status",
    "counts",
    "objects",
}
_COUNT_FIELDS = {"captured_objects", "imported_items", "skipped_duplicates", "failed_items"}
_OBJECT_FIELDS = {"id", "logical_path", "size", "sha256", "source_type"}
_SHA256 = re.compile(r"[0-9a-f]{64}\Z")


def _unique_object_pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    value = {}
    for key, item in pairs:
        if key in value:
            raise ValueError("duplicate_manifest_key")
        value[key] = item
    return value


def _nonnegative_integer(value: Any) -> bool:
    return type(value) is int and value >= 0


def _valid_v1_manifest(manifest: dict[str, Any]) -> bool:
    if set(manifest) != _SCHEMA_V1_FIELDS:
        return False
    operation_id = manifest["operation_id"]
    if not _nonnegative_integer(operation_id) or operation_id == 0:
        return False
    if manifest["operation"] != "import":
        return False
    if any(
        not isinstance(manifest[name], str) or not manifest[name]
        for name in ("source", "mode", "started_at", "finished_at", "run_status")
    ):
        return False
    status = manifest["status"]
    if not isinstance(status, str) or status not in {"completed", "incomplete"}:
        return False
    if (status == "completed") != (manifest["run_status"] == "ok"):
        return False

    counts = manifest["counts"]
    if not isinstance(counts, dict) or set(counts) != _COUNT_FIELDS:
        return False
    if any(not _nonnegative_integer(counts[name]) for name in _COUNT_FIELDS):
        return False

    objects = manifest["objects"]
    if not isinstance(objects, list) or counts["captured_objects"] != len(objects):
        return False
    if manifest["status"] == "completed" and counts["failed_items"] != 0:
        return False
    object_ids = set()
    for item in objects:
        if not isinstance(item, dict) or set(item) != _OBJECT_FIELDS:
            return False
        object_id = item["id"]
        if not _nonnegative_integer(object_id) or object_id == 0 or object_id in object_ids:
            return False
        object_ids.add(object_id)
        if item["logical_path"] != f"objects/{object_id}":
            return False
        if not _nonnegative_integer(item["size"]):
            return False
        if not isinstance(item["sha256"], str) or _SHA256.fullmatch(item["sha256"]) is None:
            return False
        if item["source_type"] is not None and not isinstance(item["source_type"], str):
            return False
    return True


def verify_import_manifest(
    payload: bytes | str,
    expected_sha256: str,
    *,
    object_bytes: Mapping[int, bytes] | None = None,
) -> dict[str, Any]:
    """Verify an import manifest's bytes and v1 schema without opening SQLite.

    Supply object bytes keyed by manifest object ID to verify the recorded set too.
    The caller resolves IDs to storage without requiring this verifier to open SQLite.
    """
    if isinstance(payload, str):
        try:
            raw = payload.encode("utf-8")
        except UnicodeEncodeError:
            return {"status": "error", "error": "invalid_manifest"}
    elif isinstance(payload, bytes):
        raw = payload
    else:
        return {"status": "error", "error": "invalid_manifest"}

    if not isinstance(expected_sha256, str) or _SHA256.fullmatch(expected_sha256) is None:
        return {"status": "error", "error": "invalid_manifest_digest"}

    actual_sha256 = hashlib.sha256(raw).hexdigest()
    if actual_sha256 != expected_sha256:
        return {"status": "error", "error": "manifest_digest_mismatch"}

    try:
        manifest = json.loads(raw.decode("utf-8"), object_pairs_hook=_unique_object_pairs)
    except (UnicodeDecodeError, json.JSONDecodeError, ValueError, RecursionError):
        return {"status": "error", "error": "invalid_manifest"}

    if not isinstance(manifest, dict):
        return {"status": "error", "error": "invalid_manifest"}
    if type(manifest.get("schema_version")) is not int or manifest["schema_version"] != 1:
        return {"status": "error", "error": "unsupported_manifest_version"}
    if not _valid_v1_manifest(manifest):
        return {"status": "error", "error": "invalid_manifest"}

    if object_bytes is not None:
        if not isinstance(object_bytes, Mapping) or any(
            type(object_id) is not int or object_id <= 0 or not isinstance(value, bytes)
            for object_id, value in object_bytes.items()
        ):
            return {"status": "error", "error": "invalid_object_bytes"}
        expected_ids = {item["id"] for item in manifest["objects"]}
        mismatches = []
        for item in sorted(manifest["objects"], key=lambda value: value["id"]):
            object_id = item["id"]
            logical_path = item["logical_path"]
            if object_id not in object_bytes:
                mismatches.append({"code": "object_missing", "logical_path": logical_path})
                continue
            raw_object = object_bytes[object_id]
            if len(raw_object) != item["size"]:
                mismatches.append({
                    "code": "object_size_mismatch",
                    "logical_path": logical_path,
                    "expected": item["size"],
                    "actual": len(raw_object),
                })
            actual_object_sha256 = hashlib.sha256(raw_object).hexdigest()
            if actual_object_sha256 != item["sha256"]:
                mismatches.append({
                    "code": "object_digest_mismatch",
                    "logical_path": logical_path,
                    "expected": item["sha256"],
                    "actual": actual_object_sha256,
                })
        for object_id in sorted(set(object_bytes) - expected_ids):
            mismatches.append({"code": "object_unexpected", "logical_path": f"objects/{object_id}"})
        if mismatches:
            return {"status": "error", "error": "object_mismatch", "mismatches": mismatches}

    return {
        "status": "verified",
        "schema_version": 1,
        "operation_id": manifest["operation_id"],
        "sha256": actual_sha256,
        "object_bytes_verified": object_bytes is not None,
    }
