from __future__ import annotations

from collections.abc import Mapping
from datetime import datetime
from typing import Any

from .backup_score import BackupCopy


_COPY_FIELDS = {"copy_id", "failure_domain", "media_type", "off_device", "off_site", "evidence_source"}
_EVIDENCE_SOURCES = {"local_vault", "replica"}
_MAX_COPIES = 20


def build_backup_copies(
    config: Any,
    freshness: Mapping[str, Any],
    replica: Mapping[str, Any] | None,
    *,
    local_reachable: bool,
) -> tuple[tuple[BackupCopy, ...], list[dict[str, Any]], list[dict[str, str]]]:
    """Validate declared topology and attach only existing local evidence."""
    if config is None:
        return (), [], []
    if not isinstance(config, Mapping):
        return (), [], [_config_error("backup_topology must be a mapping.")]

    errors = [_config_error(f"Unsupported backup_topology field: {key}.") for key in config if key != "copies"]
    raw_copies = config.get("copies", [])
    if not isinstance(raw_copies, list):
        return (), [], errors + [_config_error("backup_topology.copies must be a list.")]
    if len(raw_copies) > _MAX_COPIES:
        errors.append(_config_error(f"At most {_MAX_COPIES} backup copies can be listed; extra entries are ignored."))
        raw_copies = raw_copies[:_MAX_COPIES]

    entries: list[dict[str, Any]] = []
    seen_ids: set[str] = set()
    for index, item in enumerate(raw_copies, start=1):
        prefix = f"backup_topology.copies[{index}]"
        if not isinstance(item, Mapping):
            errors.append(_config_error(f"{prefix} must be a mapping."))
            continue
        unknown = set(item) - _COPY_FIELDS
        if unknown:
            errors.append(_config_error(f"{prefix} has unsupported field(s): {', '.join(sorted(str(key) for key in unknown))}."))
            continue

        copy_id = _text(item.get("copy_id"), f"{prefix}.copy_id", 64, required=True, errors=errors)
        if copy_id is None:
            continue
        id_key = copy_id.casefold()
        if id_key in seen_ids:
            errors.append(_config_error(f"{prefix}.copy_id duplicates another copy identifier."))
            continue

        failure_domain = _text(item.get("failure_domain"), f"{prefix}.failure_domain", 128, errors=errors)
        media_type = _text(item.get("media_type"), f"{prefix}.media_type", 64, errors=errors)
        if _has_text_error(errors, prefix):
            continue

        flags: dict[str, bool | None] = {}
        invalid = False
        for field in ("off_device", "off_site"):
            value = item.get(field)
            if value is not None and type(value) is not bool:
                errors.append(_config_error(f"{prefix}.{field} must be true, false, or omitted."))
                invalid = True
            else:
                flags[field] = value
        source = item.get("evidence_source")
        if source is not None and (not isinstance(source, str) or source not in _EVIDENCE_SOURCES):
            errors.append(_config_error(f"{prefix}.evidence_source must be local_vault, replica, or omitted."))
            invalid = True
        if invalid:
            continue
        seen_ids.add(id_key)
        entries.append({
            "copy_id": copy_id,
            "failure_domain": failure_domain,
            "media_type": media_type,
            "off_device": flags["off_device"],
            "off_site": flags["off_site"],
            "evidence_source": source,
            "prefix": prefix,
        })

    source_counts: dict[str, int] = {}
    for entry in entries:
        source = entry["evidence_source"]
        if source:
            source_counts[source] = source_counts.get(source, 0) + 1
    ambiguous_sources = {source for source, count in source_counts.items() if count > 1}
    for source in sorted(ambiguous_sources):
        errors.append(_config_error(
            f"Only one copy may use evidence_source {source}; its evidence is left unknown until the configuration is unique."
        ))

    sources = freshness.get("sources", {})
    sources = sources if isinstance(sources, Mapping) else {}
    copies: list[BackupCopy] = []
    rows: list[dict[str, Any]] = []
    for entry in entries:
        source = entry["evidence_source"]
        evidence_source = None if source in ambiguous_sources else source
        freshness_source: Mapping[str, Any] = {}
        verification_timestamp: Any = None
        verification_status = "unknown"
        reachable: bool | None = None
        integrity_verified: bool | None = None

        if evidence_source == "local_vault":
            freshness_source = _mapping(sources.get("daily_backup"))
            verification = _mapping(sources.get("full_verification"))
            reachable = local_reachable
            verification_status = str(verification.get("status", "unknown"))
            verification_timestamp = verification.get("timestamp")
            if verification_status == "current":
                integrity_verified = True
            elif verification_status == "failed":
                integrity_verified = False
        elif evidence_source == "replica":
            freshness_source = _mapping(sources.get("replica"))
            verification = _mapping(replica.get("manifest_verification")) if replica else {}
            verification_status = str(verification.get("status", "unknown"))
            verification_timestamp = verification.get("verified_at")
            if replica and replica.get("schema_version") == 2 and not _replica_freshness_is_verified(freshness_source, replica):
                freshness_source = {}
            if replica and replica.get("configured") is True:
                reachable = replica.get("status") != "unavailable"
            if (
                replica
                and replica.get("schema_version") == 2
                and verification_status == "verified"
                and verification.get("manifest_sha256") == replica.get("manifest_sha256")
            ):
                integrity_verified = True
            elif verification_status == "mismatch":
                integrity_verified = False

        freshness_status = str(freshness_source.get("status", "unknown"))
        last_backup_at = _evidence_timestamp(freshness_source) if evidence_source else None
        copy = BackupCopy(
            copy_id=entry["copy_id"],
            failure_domain=entry["failure_domain"],
            media_type=entry["media_type"],
            off_device=entry["off_device"],
            off_site=entry["off_site"],
            last_backup_at=last_backup_at,
            reachable=reachable if evidence_source else None,
            integrity_verified=integrity_verified if evidence_source else None,
        )
        copies.append(copy)
        rows.append({
            **entry,
            "evidence_source": evidence_source or "unknown",
            "freshness_status": freshness_status if evidence_source else "unknown",
            "freshness_timestamp": freshness_source.get("timestamp") if evidence_source else None,
            "reachability_status": _state(copy.reachable),
            "verification_status": verification_status if evidence_source else "unknown",
            "verification_timestamp": verification_timestamp if evidence_source else None,
        })
    return tuple(copies), rows, errors


def _text(
    value: Any,
    field: str,
    limit: int,
    *,
    required: bool = False,
    errors: list[dict[str, str]],
) -> str | None:
    if value is None and not required:
        return None
    if not isinstance(value, str):
        errors.append(_config_error(f"{field} must be text."))
        return None
    cleaned = value.strip()
    if not cleaned and not required:
        return None
    if not cleaned or len(cleaned) > limit or any(ord(char) < 32 or ord(char) == 127 for char in cleaned):
        errors.append(_config_error(f"{field} must contain 1 to {limit} printable characters."))
        return None
    return cleaned


def _has_text_error(errors: list[dict[str, str]], prefix: str) -> bool:
    return any(error["message"].startswith(prefix + ".") for error in errors)


def _mapping(value: Any) -> Mapping[str, Any]:
    return value if isinstance(value, Mapping) else {}


def _evidence_timestamp(source: Mapping[str, Any]) -> datetime | None:
    if source.get("status") not in {"current", "stale"}:
        return None
    value = source.get("timestamp")
    if not isinstance(value, str):
        return None
    try:
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None
    if parsed.tzinfo is None or parsed.utcoffset() is None:
        return None
    return parsed


def _replica_freshness_is_verified(source: Mapping[str, Any], replica: Mapping[str, Any]) -> bool:
    evidence = _mapping(source.get("evidence"))
    verification = _mapping(evidence.get("manifest_verification"))
    digest = replica.get("manifest_sha256")
    return (
        source.get("status") in {"current", "stale"}
        and evidence.get("replica_status") == "completed"
        and isinstance(digest, str)
        and evidence.get("manifest_sha256") == digest
        and verification.get("status") == "verified"
        and verification.get("manifest_sha256") == digest
    )


def _state(value: bool | None) -> str:
    return "yes" if value is True else "no" if value is False else "unknown"


def _config_error(message: str) -> dict[str, str]:
    return {"message": message, "action": "Correct backup_topology in the vault config.yaml and reload the dashboard."}
