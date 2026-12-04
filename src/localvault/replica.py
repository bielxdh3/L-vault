from __future__ import annotations

import hashlib
import json
import os
import shutil
import sqlite3
import stat
import uuid
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

from . import db
from .config import VaultPaths, load_config
from .utils import atomic_copy, atomic_write_text, copy_preserve, sha256_file, utc_now


MANIFEST_NAME = ".localvault_replica_manifest.json"
MANIFEST_DIRECTORY = ".localvault_manifests"
VERIFICATION_CACHE_NAME = ".localvault_replica_verification.json"
STAGING_PREFIX = ".localvault_replica_staging_"
MAX_ITEMS = 10000
MAX_MANIFEST_CHAIN = 10000
MAX_VERIFICATION_CACHE_BYTES = 1_048_576
SUPPORTED_MANIFEST_VERSIONS = {1, 2}
SAFE_CONFIG_NAMES = {"config.yaml", "config.example.yaml"}
EXCLUDED_NAMES = {"auth.json", "token.json", "gmail_token.json", "google_oauth_client_secret.json"}


class ReplicaValidationError(ValueError):
    pass


@dataclass
class ReplicaItem:
    relative: str
    source: Path | None
    source_hash: str | None
    size: int
    category: str
    action: str = "copy"
    status: str = "planned"
    error: str | None = None

    def public(self) -> dict[str, Any]:
        item = {
            "path": self.relative,
            "category": self.category,
            "action": self.action,
            "status": self.status,
            "size": self.size,
        }
        if self.source_hash:
            item["sha256"] = self.source_hash
        if self.error:
            item["error"] = self.error[:240]
        return item


@dataclass
class ReplicaPlan:
    source_root: Path
    destination_root: Path
    items: list[ReplicaItem] = field(default_factory=list)
    errors: list[str] = field(default_factory=list)
    stale: bool = False
    incomplete: bool = False

    def public(self) -> dict[str, Any]:
        counts = _counts(self.items)
        status = "incomplete" if self.errors else ("stale" if self.stale else ("incomplete" if self.incomplete else "planned"))
        return {
            "schema": 1,
            "status": status,
            "source": "vault",
            "destination": str(self.destination_root),
            "counts": counts,
            "stale": self.stale,
            "incomplete": self.incomplete,
            "items": [item.public() for item in self.items[:MAX_ITEMS]],
            "errors": self.errors[:MAX_ITEMS],
        }


@dataclass
class ReplicaResult:
    plan: ReplicaPlan
    status: str
    manifest_path: Path | None = None
    errors: list[str] = field(default_factory=list)
    manifest_sha256: str | None = None
    manifest_version: int | None = None

    def public(self) -> dict[str, Any]:
        payload = self.plan.public()
        payload["status"] = self.status
        payload["manifest"] = ({
            "path": self.manifest_path.relative_to(self.plan.destination_root).as_posix(),
            "sha256": self.manifest_sha256,
            "schema_version": self.manifest_version,
        } if self.manifest_path else None)
        payload["errors"] = (self.plan.errors + self.errors)[:MAX_ITEMS]
        return payload


def configured_destination(p: VaultPaths) -> Path | None:
    value = load_config(p.root).get("replica", {}).get("destination")
    if not value:
        return None
    candidate = Path(str(value)).expanduser()
    return candidate if candidate.is_absolute() else p.root / candidate


def plan_replica(p: VaultPaths, destination: Path | None = None) -> ReplicaPlan:
    destination = destination or configured_destination(p)
    if destination is None:
        raise ReplicaValidationError("Replica destination is not configured; supply --destination.")
    source_root = _validate_source_root(p.root / "vault")
    destination_root = _validate_destination(destination, source_root)
    items: list[ReplicaItem] = []
    errors: list[str] = []
    for path in _walk_files(source_root):
        try:
            digest = sha256_file(path)
            relative = str(path.relative_to(p.root)).replace("\\", "/")
            items.append(ReplicaItem(relative, path, digest, path.stat().st_size, "vault"))
        except (OSError, ReplicaValidationError) as exc:
            errors.append(str(exc))
    for config_name in sorted(SAFE_CONFIG_NAMES):
        config_path = p.config / config_name
        if config_path.exists():
            try:
                _validate_regular(config_path, "config")
                items.append(ReplicaItem(f"config/{config_name}", config_path, sha256_file(config_path), config_path.stat().st_size, "config"))
            except (OSError, ReplicaValidationError) as exc:
                errors.append(str(exc))
    if p.db.exists():
        _validate_regular(p.db, "database")
        items.append(ReplicaItem("db/localvault.sqlite", p.db, None, p.db.stat().st_size, "sqlite_snapshot", action="snapshot"))
    previous = _read_manifest(destination_root / MANIFEST_NAME)
    if previous.get("schema") == 2:
        verification = verify_replica_manifest(destination_root)
        if verification["status"] != "verified":
            errors.append("Existing replica manifest does not match its recorded snapshot.")
    current = {item.relative for item in items}
    old_items = previous.get("items", [])
    if not isinstance(old_items, list):
        errors.append("Replica manifest item list is invalid.")
        old_items = []
    for old in old_items:
        if not isinstance(old, dict):
            errors.append("Replica manifest contains an invalid item.")
            continue
        relative = str(old.get("path", ""))
        if relative and not _safe_relative(relative):
            errors.append("Replica manifest contains an unsafe relative path.")
            continue
        if relative and relative not in current:
            target = destination_root / relative
            try:
                _validate_target(target, destination_root, source_root)
                if target.exists():
                    items.append(ReplicaItem(relative, None, old.get("sha256"), int(old.get("size", 0) or 0), str(old.get("category", "vault")), action="preserve", status="source_missing_preserved"))
                else:
                    items.append(ReplicaItem(relative, None, old.get("sha256"), int(old.get("size", 0) or 0), str(old.get("category", "vault")), action="preserve", status="source_missing", error="Source item disappeared and no replica copy exists."))
            except (ReplicaValidationError, TypeError, ValueError) as exc:
                errors.append(str(exc))
    stale = any(item.status.startswith("source_missing") for item in items)
    incomplete = any(destination_root.parent.glob(f"{STAGING_PREFIX}*"))
    return ReplicaPlan(source_root, destination_root, items[:MAX_ITEMS], errors, stale, incomplete)


def execute_replica(p: VaultPaths, plan: ReplicaPlan, *, dry_run: bool = False) -> ReplicaResult:
    _validate_destination(plan.destination_root, plan.source_root)
    if dry_run:
        return ReplicaResult(plan, "dry_run")
    if plan.errors:
        return ReplicaResult(plan, "rejected")
    free = shutil.disk_usage(plan.destination_root.parent).free
    minimum_gb = float(load_config(p.root).get("safety", {}).get("minimum_free_gb", 20))
    required_bytes = sum(item.size for item in plan.items if item.status == "planned")
    if free < max(int(minimum_gb * 1024**3), required_bytes):
        return ReplicaResult(plan, "low_space", errors=["Replica destination is below the configured free-space threshold."])
    stage = plan.destination_root.parent / f"{STAGING_PREFIX}{os.getpid()}_{uuid.uuid4().hex[:8]}"
    stage.mkdir(parents=True)
    operation_id = uuid.uuid4().hex
    started_at = utc_now()
    promoted = 0
    skipped = 0
    errors: list[str] = []
    try:
        configured = configured_destination(p)
        cache_evidence = configured is not None and _same_path(configured, plan.destination_root)
        if cache_evidence:
            clear_replica_verification(p)
        for item in plan.items:
            if item.status.startswith("source_missing"):
                continue
            try:
                if item.category == "sqlite_snapshot":
                    staged = stage / item.relative
                    _snapshot_database(p.db, staged, p.root / "vault", plan.destination_root / "vault")
                    digest = sha256_file(staged)
                    size = staged.stat().st_size
                else:
                    if item.source is None:
                        continue
                    staged = stage / item.relative
                    size = copy_preserve(item.source, staged)
                    digest = sha256_file(staged)
                    if digest != item.source_hash:
                        raise ValueError("Replica copy failed SHA-256 verification.")
                target = plan.destination_root / item.relative
                _validate_target(target, plan.destination_root, plan.source_root)
                item.size = size
                item.source_hash = digest
                if target.is_file() and sha256_file(target) == digest:
                    item.action = "skip"
                    item.status = "skipped"
                    skipped += 1
                    staged.unlink(missing_ok=True)
                    continue
                target.parent.mkdir(parents=True, exist_ok=True)
                os.replace(staged, target)
                item.size = size
                item.source_hash = digest
                item.status = "copied"
                promoted += 1
            except (OSError, ValueError, ReplicaValidationError) as exc:
                item.status = "error"
                item.error = str(exc)
                errors.append(str(exc))
        status = "incomplete" if errors else ("stale" if plan.stale else "completed")
        result = ReplicaResult(plan, status, errors=errors)
        if status == "completed":
            try:
                result.manifest_path, result.manifest_sha256, result.manifest_version = _publish_manifest(
                    plan.destination_root, plan, operation_id, started_at
                )
                pointer = _manifest_pointer(result.manifest_path, result.manifest_sha256, result.manifest_version)
                pointer_path = plan.destination_root / MANIFEST_NAME
                _reject_links(pointer_path, "Replica manifest pointer")
                if pointer_path.exists():
                    _validate_regular(pointer_path, "Replica manifest pointer")
                atomic_write_text(pointer_path, json.dumps(pointer, indent=2, ensure_ascii=False), encoding="utf-8")
                if cache_evidence and result.manifest_version == 2:
                    evidence = _verification_result(
                        "verified", 2,
                        result.manifest_path.relative_to(plan.destination_root).as_posix(),
                        result.manifest_sha256, len(plan.items), [],
                    )
                    persist_replica_verification(p, plan.destination_root, evidence)
            except (OSError, ValueError, ReplicaValidationError) as exc:
                result.status = "incomplete"
                result.errors.append(f"Could not publish completed replica manifest: {str(exc)[:240]}")
                result.manifest_path = None
                result.manifest_sha256 = None
                result.manifest_version = None
        else:
            result.manifest_path = None
        return result
    finally:
        if not errors:
            shutil.rmtree(stage, ignore_errors=False)


def replica_status(p: VaultPaths) -> dict[str, Any]:
    destination = configured_destination(p)
    if destination is None:
        return {"status": "not_configured"}
    destination = destination.expanduser()
    pointer_path = destination / MANIFEST_NAME
    try:
        _reject_links(destination, "Replica destination")
        _validate_regular(destination, "Replica destination", directory=True)
        _reject_links(pointer_path, "Replica manifest pointer")
        _validate_regular(pointer_path, "Replica manifest pointer")
    except (OSError, ReplicaValidationError):
        return {"status": "unavailable", "configured": True}
    data = _read_manifest(pointer_path)
    result = {
        "status": str(data.get("status", "stale")),
        "configured": True,
        "manifest": MANIFEST_NAME,
        "manifest_sha256": data.get("manifest_sha256"),
        "schema_version": data.get("schema", 1),
    }
    if data.get("schema") != 2:
        return result
    result["manifest_pointer"] = MANIFEST_NAME
    relative = data.get("manifest_file")
    expected_digest = data.get("manifest_sha256")
    if not isinstance(relative, str) or not _safe_manifest_file(relative):
        result["manifest_verification"] = _verification_result("invalid", 2, None, expected_digest, 0, [{"code": "invalid_manifest_path", "path": MANIFEST_NAME}])
        result["manifest"] = None
        return result
    manifest_path = destination / relative
    try:
        _reject_links(manifest_path, "Replica manifest")
        _validate_regular(manifest_path, "Replica manifest")
        raw = manifest_path.read_bytes()
        actual_digest = hashlib.sha256(raw).hexdigest()
        if actual_digest != expected_digest:
            raise ReplicaValidationError("Replica manifest digest does not match its pointer.")
        manifest = json.loads(raw)
    except (OSError, UnicodeDecodeError, json.JSONDecodeError, ReplicaValidationError):
        result["manifest_verification"] = _verification_result("mismatch", 2, relative, expected_digest, 0, [{"code": "manifest_digest_or_file_mismatch", "path": relative}])
        result["manifest"] = None
        return result

    pointer_body = {key: value for key, value in data.items() if key not in {"schema", "manifest_file", "manifest_sha256", "errors"}}
    if not isinstance(manifest, dict) or manifest != pointer_body:
        result["manifest_verification"] = _verification_result("mismatch", 2, relative, actual_digest, 0, [{"code": "manifest_pointer_mismatch", "path": MANIFEST_NAME}])
        result["manifest"] = None
        return result

    items = manifest.get("items")
    if not isinstance(items, list) or len(items) > MAX_ITEMS:
        result["manifest_verification"] = _verification_result("invalid", 2, relative, actual_digest, 0, [{"code": "invalid_items", "path": relative}])
        result["manifest"] = None
        return result
    verification = _read_cached_replica_verification(p, destination, relative, actual_digest, len(items))
    result["manifest_verification"] = verification
    if verification["status"] == "verified":
        operation = manifest.get("operation")
        completed_at = operation.get("completed_at") if isinstance(operation, dict) else None
        result["manifest"] = {"operation": {"completed_at": completed_at}}
        result["manifest_path"] = relative
    else:
        result["manifest"] = None
    return result


def persist_replica_verification(p: VaultPaths, destination_root: Path, verification: dict[str, Any]) -> bool:
    root = Path(destination_root)
    configured = configured_destination(p)
    if configured is None or not _same_path(configured, root):
        return False
    pointer_path = root / MANIFEST_NAME
    _reject_links(pointer_path, "Replica manifest pointer")
    _validate_regular(pointer_path, "Replica manifest pointer")
    pointer = _read_manifest(pointer_path)
    if pointer.get("schema") != 2:
        return False
    relative = pointer.get("manifest_file")
    digest = pointer.get("manifest_sha256")
    if not isinstance(relative, str) or not _safe_manifest_file(relative):
        return False
    manifest_path = root / relative
    _reject_links(manifest_path, "Replica manifest")
    _validate_regular(manifest_path, "Replica manifest")
    raw = manifest_path.read_bytes()
    if hashlib.sha256(raw).hexdigest() != digest:
        return False
    manifest = json.loads(raw)
    pointer_body = {key: value for key, value in pointer.items() if key not in {"schema", "manifest_file", "manifest_sha256", "errors"}}
    if not isinstance(manifest, dict) or manifest != pointer_body:
        return False
    manifest_items = manifest.get("items")
    if not isinstance(manifest_items, list) or len(manifest_items) > MAX_ITEMS:
        return False
    verified_at = utc_now()
    cached = _validated_cached_verification(verification, relative, digest, verified_at, len(manifest_items))
    if cached["status"] == "invalid":
        return False
    record = {
        "schema": 1,
        "destination": _path_key(root),
        "verification": cached,
        "verified_at": verified_at,
    }
    cache_path = p.config / VERIFICATION_CACHE_NAME
    _reject_links(p.config, "Vault config directory")
    _validate_regular(p.config, "Vault config directory", directory=True)
    if cache_path.exists() or cache_path.is_symlink():
        _reject_links(cache_path, "Replica verification cache")
        _validate_regular(cache_path, "Replica verification cache")
    atomic_write_text(cache_path, json.dumps(record, indent=2, ensure_ascii=False), encoding="utf-8")
    return True


def clear_replica_verification(p: VaultPaths) -> None:
    cache_path = p.config / VERIFICATION_CACHE_NAME
    if not cache_path.exists() and not cache_path.is_symlink():
        return
    _reject_links(cache_path, "Replica verification cache")
    _validate_regular(cache_path, "Replica verification cache")
    cache_path.unlink()


def _read_cached_replica_verification(
    p: VaultPaths, destination: Path, relative: str, digest: str, item_count: int,
) -> dict[str, Any]:
    cache_path = p.config / VERIFICATION_CACHE_NAME
    if not cache_path.exists() and not cache_path.is_symlink():
        return _verification_result("missing", 2, relative, digest, 0, [{"code": "verification_evidence_missing", "path": relative}])
    try:
        _reject_links(p.config, "Vault config directory")
        _validate_regular(p.config, "Vault config directory", directory=True)
        _reject_links(cache_path, "Replica verification cache")
        _validate_regular(cache_path, "Replica verification cache")
        raw = cache_path.read_bytes()
        if len(raw) > MAX_VERIFICATION_CACHE_BYTES:
            raise ReplicaValidationError("Replica verification cache is too large.")
        record = json.loads(raw)
    except (OSError, UnicodeDecodeError, json.JSONDecodeError, ReplicaValidationError):
        return _verification_result("invalid", 2, relative, digest, 0, [{"code": "invalid_verification_cache", "path": str(cache_path.name)}])
    if (
        not isinstance(record, dict)
        or set(record) != {"schema", "destination", "verification", "verified_at"}
        or record.get("schema") != 1
        or record.get("destination") != _path_key(destination)
    ):
        return _verification_result("mismatch", 2, relative, digest, 0, [{"code": "verification_cache_destination_mismatch", "path": str(cache_path.name)}])
    verification = _validated_cached_verification(record.get("verification"), relative, digest, record.get("verified_at"), item_count)
    if verification["status"] in {"verified", "mismatch"}:
        verification["verified_at"] = record["verified_at"]
    return verification


def _validated_cached_verification(
    value: Any, relative: str, digest: Any, checked_at: Any, item_count: int,
) -> dict[str, Any]:
    if not isinstance(value, dict):
        return _verification_result("missing", 2, relative, digest, 0, [{"code": "verification_evidence_missing", "path": relative}])
    mismatches = value.get("mismatches")
    if (
        set(value) != {"status", "schema_version", "manifest_path", "manifest_sha256", "checked_count", "mismatches"}
        or value.get("schema_version") != 2
        or value.get("manifest_sha256") != digest
        or value.get("manifest_path") != relative
        or value.get("status") not in {"verified", "mismatch"}
        or type(value.get("checked_count")) is not int
        or value["checked_count"] < 0
        or value["checked_count"] > MAX_ITEMS
        or not isinstance(digest, str)
        or len(digest) != 64
        or any(character not in "0123456789abcdef" for character in digest)
        or not isinstance(checked_at, str)
        or not _valid_verification_timestamp(checked_at)
        or not isinstance(mismatches, list)
        or len(mismatches) > MAX_ITEMS
        or any(
            not isinstance(item, dict)
            or set(item) - {"code", "path", "expected", "actual"}
            or not isinstance(item.get("code"), str)
            or not isinstance(item.get("path"), str)
            or any(not isinstance(item.get(key), str) for key in ("expected", "actual") if key in item)
            or any(len(item.get(key, "")) > 512 for key in ("code", "path", "expected", "actual"))
            for item in mismatches
        )
        or (value["status"] == "verified" and (mismatches or value["checked_count"] != item_count))
        or (value["status"] == "mismatch" and not mismatches)
    ):
        return _verification_result("invalid", 2, relative, digest, 0, [{"code": "invalid_cached_verification", "path": relative}])
    return {key: value[key] for key in ("status", "schema_version", "manifest_path", "manifest_sha256", "checked_count", "mismatches")}


def _valid_verification_timestamp(value: str) -> bool:
    try:
        parsed = datetime.fromisoformat(value)
    except ValueError:
        return False
    return parsed.tzinfo is not None and parsed.utcoffset() == timezone.utc.utcoffset(parsed)


def _path_key(path: Path) -> str:
    return os.path.normcase(str(Path(path).expanduser().resolve(strict=False)))


def _same_path(first: Path, second: Path) -> bool:
    return _path_key(first) == _path_key(second)


def verify_replica_manifest(destination_root: Path) -> dict[str, Any]:
    root = Path(destination_root)
    pointer_path = root / MANIFEST_NAME
    if pointer_path.exists() or pointer_path.is_symlink():
        try:
            _reject_links(pointer_path, "Replica manifest pointer")
            _validate_regular(pointer_path, "Replica manifest pointer")
        except (OSError, ReplicaValidationError):
            return _verification_result("invalid", 0, MANIFEST_NAME, None, 0, [{"code": "unsafe_manifest_pointer", "path": MANIFEST_NAME}])
    pointer = _read_manifest(pointer_path)
    schema = pointer.get("schema", 1)
    if not isinstance(schema, int) or isinstance(schema, bool) or schema not in SUPPORTED_MANIFEST_VERSIONS:
        return _verification_result("unsupported_version", schema, None, None, 0, [{"code": "unsupported_version", "path": MANIFEST_NAME}])
    if pointer.get("status") != "completed":
        return _verification_result("incomplete", schema, None, None, 0, [{"code": "operation_incomplete", "path": MANIFEST_NAME}])

    manifest_path = pointer_path
    manifest_sha256 = None
    if schema == 2:
        relative = pointer.get("manifest_file")
        if not isinstance(relative, str) or not _safe_manifest_file(relative):
            return _verification_result("invalid", schema, None, None, 0, [{"code": "invalid_manifest_path", "path": MANIFEST_NAME}])
        manifest_path = root / relative
        expected_digest = pointer.get("manifest_sha256")
        if not isinstance(expected_digest, str) or len(expected_digest) != 64 or any(character not in "0123456789abcdef" for character in expected_digest) or Path(relative).stem != expected_digest:
            return _verification_result("invalid", schema, relative, expected_digest, 0, [{"code": "invalid_manifest_reference", "path": MANIFEST_NAME}])
        try:
            _reject_links(manifest_path, "Replica manifest")
            _validate_regular(manifest_path, "Replica manifest")
            raw = manifest_path.read_bytes()
        except (OSError, ReplicaValidationError):
            return _verification_result("mismatch", schema, relative, expected_digest, 0, [{"code": "manifest_missing", "path": relative}])
        manifest_sha256 = hashlib.sha256(raw).hexdigest()
        if manifest_sha256 != expected_digest:
            return _verification_result("mismatch", schema, relative, expected_digest, 0, [{
                "code": "manifest_digest_mismatch", "path": relative,
                "expected": str(expected_digest or ""), "actual": manifest_sha256,
            }])
        try:
            manifest = json.loads(raw)
        except (UnicodeDecodeError, json.JSONDecodeError):
            return _verification_result("invalid", schema, relative, manifest_sha256, 0, [{"code": "invalid_manifest_json", "path": relative}])
        if not isinstance(manifest, dict) or manifest.get("schema_version") != 2 or manifest.get("status") != "completed":
            return _verification_result("invalid", schema, relative, manifest_sha256, 0, [{"code": "invalid_manifest_schema", "path": relative}])
        pointer_body = {key: value for key, value in pointer.items() if key not in {"schema", "manifest_file", "manifest_sha256", "errors"}}
        if manifest != pointer_body:
            return _verification_result("mismatch", schema, relative, manifest_sha256, 0, [{"code": "manifest_pointer_mismatch", "path": MANIFEST_NAME}])
        chain_mismatches = _verify_manifest_chain(root, manifest, manifest_sha256)
        if chain_mismatches:
            return _verification_result("mismatch", schema, relative, manifest_sha256, 0, chain_mismatches)
    else:
        manifest = pointer
        try:
            manifest_sha256 = hashlib.sha256(_canonical_json(manifest)).hexdigest()
        except (TypeError, ValueError):
            return _verification_result("invalid", schema, MANIFEST_NAME, None, 0, [{"code": "invalid_legacy_manifest", "path": MANIFEST_NAME}])

    items = manifest.get("items")
    if not isinstance(items, list):
        return _verification_result("invalid", schema, manifest_path.relative_to(root).as_posix(), manifest_sha256, 0, [{"code": "invalid_items", "path": manifest_path.relative_to(root).as_posix()}])
    mismatches: list[dict[str, str]] = []
    checked = 0
    seen: set[str] = set()
    for item in items:
        if not isinstance(item, dict):
            mismatches.append({"code": "invalid_item", "path": manifest_path.relative_to(root).as_posix()})
            continue
        relative = item.get("path")
        if not isinstance(relative, str) or not _safe_relative(relative) or relative in seen:
            mismatches.append({"code": "invalid_or_duplicate_path", "path": str(relative or "")})
            continue
        seen.add(relative)
        if schema == 2 and (
            not isinstance(item.get("object_id"), str)
            or item.get("object_id") != item.get("sha256")
            or not isinstance(item.get("source_type"), str)
            or item.get("source_type") not in {"vault", "config", "sqlite_snapshot"}
            or not isinstance(item.get("sha256"), str)
            or len(item["sha256"]) != 64
            or any(character not in "0123456789abcdef" for character in item["sha256"])
            or not isinstance(item.get("size"), int)
            or isinstance(item.get("size"), bool)
            or item["size"] < 0
        ):
            mismatches.append({"code": "invalid_item_metadata", "path": relative})
            continue
        target = root / relative
        try:
            if not _under(target.resolve(strict=False), root.resolve(strict=False)):
                raise ReplicaValidationError("Manifest path escapes its destination.")
            _reject_links(target, "Manifest object")
            _validate_regular(target, "Manifest object")
            actual_size = target.stat().st_size
            actual_hash = sha256_file(target)
        except (OSError, ReplicaValidationError):
            mismatches.append({"code": "missing_or_unsafe", "path": relative})
            continue
        checked += 1
        try:
            expected_size = int(item.get("size", 0) or 0)
        except (TypeError, ValueError):
            mismatches.append({"code": "invalid_item_size", "path": relative})
            continue
        if actual_size != expected_size:
            mismatches.append({"code": "size_mismatch", "path": relative, "expected": str(expected_size), "actual": str(actual_size)})
        expected_hash = item.get("sha256")
        if expected_hash and actual_hash != expected_hash:
            mismatches.append({"code": "sha256_mismatch", "path": relative, "expected": str(expected_hash), "actual": actual_hash})
    mismatches.sort(key=lambda item: (item["path"], item["code"], item.get("expected", ""), item.get("actual", "")))
    result_status = "mismatch" if mismatches else "verified"
    return _verification_result(result_status, schema, manifest_path.relative_to(root).as_posix(), manifest_sha256, checked, mismatches)


def _publish_manifest(destination: Path, plan: ReplicaPlan, operation_id: str, started_at: str) -> tuple[Path, str, int]:
    completed_at = utc_now()
    previous = _read_manifest(destination / MANIFEST_NAME)
    previous_digest = previous.get("manifest_sha256") if previous.get("schema") == 2 else None
    if previous_digest is None and previous.get("schema", 1) == 1 and previous.get("status") == "completed":
        previous_raw = _canonical_json(previous)
        previous_digest = hashlib.sha256(previous_raw).hexdigest()
        _store_content_addressed_manifest(destination, previous_raw, previous_digest)
    items = []
    for item in sorted(plan.items, key=lambda value: value.relative):
        if item.status not in {"copied", "skipped"} or not item.source_hash:
            raise ReplicaValidationError("A replica manifest cannot include an incomplete item set.")
        items.append({
            "object_id": item.source_hash,
            "path": item.relative,
            "source_type": item.category,
            "size": item.size,
            "sha256": item.source_hash,
            "action": item.action,
        })
    manifest = {
        "schema_version": 2,
        "status": "completed",
        "operation_id": operation_id,
        "operation": {
            "type": "replica",
            "source_type": "localvault_vault",
            "started_at": started_at,
            "completed_at": completed_at,
        },
        "previous_manifest_sha256": previous_digest,
        "counts": _counts(plan.items),
        "items": items,
    }
    raw = _canonical_json(manifest)
    digest = hashlib.sha256(raw).hexdigest()
    manifest_path = _store_content_addressed_manifest(destination, raw, digest)
    return manifest_path, digest, 2


def _store_content_addressed_manifest(destination: Path, raw: bytes, digest: str) -> Path:
    relative = f"{MANIFEST_DIRECTORY}/{digest}.json"
    manifest_path = destination / relative
    _reject_links(manifest_path.parent, "Replica manifest directory")
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    _validate_regular(manifest_path.parent, "Replica manifest directory", directory=True)
    try:
        with manifest_path.open("xb") as stream:
            stream.write(raw)
            stream.flush()
            os.fsync(stream.fileno())
    except FileExistsError:
        _reject_links(manifest_path, "Replica manifest")
        _validate_regular(manifest_path, "Replica manifest")
        if manifest_path.read_bytes() != raw:
            raise ReplicaValidationError("Content-addressed replica manifest path contains different data.")
    return manifest_path


def _verify_manifest_chain(root: Path, manifest: dict[str, Any], current_digest: str) -> list[dict[str, str]]:
    previous = manifest.get("previous_manifest_sha256")
    seen = {current_digest}
    for _ in range(MAX_MANIFEST_CHAIN):
        if previous is None:
            return []
        if not isinstance(previous, str) or len(previous) != 64 or any(character not in "0123456789abcdef" for character in previous):
            return [{"code": "invalid_manifest_chain_reference", "path": MANIFEST_NAME}]
        if previous in seen:
            return [{"code": "manifest_chain_cycle", "path": f"{MANIFEST_DIRECTORY}/{previous}.json"}]
        seen.add(previous)
        relative = f"{MANIFEST_DIRECTORY}/{previous}.json"
        path = root / relative
        try:
            _reject_links(path, "Replica manifest history")
            _validate_regular(path, "Replica manifest history")
            raw = path.read_bytes()
        except (OSError, ReplicaValidationError):
            return [{"code": "manifest_chain_missing", "path": relative}]
        actual = hashlib.sha256(raw).hexdigest()
        if actual != previous:
            return [{"code": "manifest_chain_digest_mismatch", "path": relative, "expected": previous, "actual": actual}]
        try:
            older = json.loads(raw)
        except (UnicodeDecodeError, json.JSONDecodeError):
            return [{"code": "manifest_chain_invalid_json", "path": relative}]
        if not isinstance(older, dict):
            return [{"code": "manifest_chain_invalid_schema", "path": relative}]
        version = older.get("schema_version", older.get("schema", 1))
        if not isinstance(version, int) or isinstance(version, bool) or version not in SUPPORTED_MANIFEST_VERSIONS or older.get("status") != "completed":
            return [{"code": "manifest_chain_invalid_schema", "path": relative}]
        previous = older.get("previous_manifest_sha256") if version == 2 else None
    return [{"code": "manifest_chain_too_long", "path": MANIFEST_NAME}]


def _manifest_pointer(manifest_path: Path, digest: str, version: int) -> dict[str, Any]:
    raw = json.loads(manifest_path.read_text(encoding="utf-8"))
    return {
        "schema": version,
        **raw,
        "manifest_file": manifest_path.relative_to(manifest_path.parents[1]).as_posix(),
        "manifest_sha256": digest,
        "errors": [],
    }


def _verification_result(status: str, schema: int, manifest_path: str | None, digest: Any, checked: int, mismatches: list[dict[str, str]]) -> dict[str, Any]:
    return {
        "status": status,
        "schema_version": schema,
        "manifest_path": manifest_path,
        "manifest_sha256": digest,
        "checked_count": checked,
        "mismatches": mismatches,
    }


def _safe_manifest_file(value: str) -> bool:
    path = Path(value)
    return path.as_posix() == value and path.parts[0:1] == (MANIFEST_DIRECTORY,) and len(path.parts) == 2 and path.suffix == ".json" and _safe_relative(value)


def _canonical_json(value: Any) -> bytes:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")


def _snapshot_database(source: Path, target: Path, source_vault: Path, replica_vault: Path) -> None:
    target.parent.mkdir(parents=True, exist_ok=True)
    source_conn = sqlite3.connect(source)
    target_conn = sqlite3.connect(target)
    try:
        source_conn.backup(target_conn)
        target_conn.commit()
    finally:
        target_conn.close()
        source_conn.close()
    check = sqlite3.connect(target)
    try:
        check.execute("SELECT name FROM sqlite_master WHERE type='table' LIMIT 1").fetchone()
    finally:
        check.close()
    rebased = sqlite3.connect(target)
    try:
        rows = rebased.execute("SELECT id,path FROM files").fetchall()
        for file_id, path in rows:
            candidate = Path(str(path))
            try:
                relative = candidate.resolve().relative_to(source_vault.resolve())
            except (OSError, ValueError):
                continue
            rebased.execute("UPDATE files SET path=? WHERE id=?", (str(replica_vault / relative), file_id))
        rebased.commit()
    finally:
        rebased.close()


def _validate_source_root(source: Path) -> Path:
    resolved = source.resolve(strict=False)
    try:
        _validate_regular(source, "Vault source", directory=True)
    except OSError as exc:
        raise ReplicaValidationError("Vault source is not available.") from exc
    return resolved


def _validate_destination(destination: Path, source_root: Path) -> Path:
    raw = Path(destination).expanduser()
    if ".." in raw.parts:
        raise ReplicaValidationError("Replica destination traversal is not allowed.")
    resolved = raw.resolve(strict=False)
    if _overlap(resolved, source_root) or resolved == Path(resolved.anchor):
        raise ReplicaValidationError("Replica destination must be separate from the source vault.")
    _reject_links(raw, "Replica destination")
    if resolved.exists() and not resolved.is_dir():
        raise ReplicaValidationError("Replica destination must be a directory.")
    return resolved


def _validate_target(target: Path, destination: Path, source_root: Path) -> None:
    resolved = target.resolve(strict=False)
    if not _under(resolved, destination) or _overlap(resolved, source_root):
        raise ReplicaValidationError("Replica target escapes the destination or overlaps the source vault.")
    _reject_links(target, "Replica target")
    if target.exists() and not target.is_file():
        raise ReplicaValidationError("Replica target is not a regular file.")


def _walk_files(root: Path):
    for current, directories, files in os.walk(root, followlinks=False):
        current_path = Path(current)
        for name in directories + files:
            path = current_path / name
            try:
                info = os.lstat(path)
            except OSError as exc:
                raise ReplicaValidationError(f"Replica source cannot be inspected safely: {path.name}") from exc
            if _link_or_special(info):
                raise ReplicaValidationError("Replica source contains a symlink, reparse point, or special device.")
        for name in files:
            path = current_path / name
            _validate_regular(path, "Replica source")
            yield path


def _validate_regular(path: Path, label: str, directory: bool = False) -> None:
    info = os.lstat(path)
    if _link_or_special(info) or (stat.S_ISDIR(info.st_mode) != directory) or (not directory and not stat.S_ISREG(info.st_mode)):
        raise ReplicaValidationError(f"{label} is not a safe regular path.")


def _reject_links(path: Path, label: str) -> None:
    current = Path(path.anchor) if path.anchor else Path()
    parts = path.parts[1:] if path.anchor else path.parts
    for part in parts:
        current /= part
        if not current.exists():
            break
        try:
            if _link_or_special(os.lstat(current)):
                raise ReplicaValidationError(f"{label} contains a symlink, reparse point, or special device.")
        except OSError as exc:
            raise ReplicaValidationError(f"{label} cannot be inspected safely.") from exc


def _link_or_special(info: os.stat_result) -> bool:
    reparse = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
    return (
        stat.S_ISLNK(info.st_mode)
        or stat.S_ISCHR(info.st_mode)
        or stat.S_ISBLK(info.st_mode)
        or stat.S_ISFIFO(info.st_mode)
        or bool(getattr(info, "st_file_attributes", 0) & reparse)
    )


def _under(path: Path, root: Path) -> bool:
    return path == root or root in path.parents


def _overlap(first: Path, second: Path) -> bool:
    return _under(first, second) or _under(second, first)


def _read_manifest(path: Path) -> dict[str, Any]:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        return data if isinstance(data, dict) else {}
    except (OSError, UnicodeDecodeError, json.JSONDecodeError):
        return {"status": "incomplete"}


def _safe_relative(value: str) -> bool:
    path = Path(value)
    return not path.is_absolute() and ".." not in path.parts and "\\" not in value


def _counts(items: list[ReplicaItem]) -> dict[str, int]:
    return {
        "selected": len(items),
        "copied": sum(item.status == "copied" for item in items),
        "skipped": sum(item.status == "skipped" for item in items),
        "preserved": sum(item.status == "source_missing_preserved" for item in items),
        "failed": sum(item.status in {"error", "source_missing"} for item in items),
        "bytes": sum(item.size for item in items if item.status == "copied"),
    }
