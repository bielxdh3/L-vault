"""Read-only SQLite query for the authenticated local life timeline."""

from __future__ import annotations

import json
import re
import sqlite3
from dataclasses import dataclass
from datetime import date, datetime, timezone
from email.utils import getaddresses, parsedate_to_datetime
from typing import Any

from .timeline_projection import TimelinePage, _date_bound, _selected_evidence

_SHA256 = re.compile(r"^[0-9a-fA-F]{64}$")
_CONFIDENCE_SCORE = {"high": 3, "medium": 2, "low": 1}


@dataclass(frozen=True)
class TimelineFilterOptions:
    sources: tuple[str, ...]
    media_types: tuple[str, ...]
    location_available: bool


def timeline_filter_options(connection: sqlite3.Connection) -> TimelineFilterOptions:
    """Return small filter lists without fetching source records."""
    sources: list[str] = []
    media_types: list[str] = []
    has_gmail = bool(connection.execute("SELECT EXISTS(SELECT 1 FROM gmail_messages)").fetchone()[0])
    photo_media = [
        str(row[0])
        for row in connection.execute(
            "SELECT DISTINCT COALESCE(NULLIF(media_type, ''), 'photo') FROM photo_items ORDER BY 1"
        ).fetchall()
    ]
    if has_gmail:
        sources.append("gmail")
        media_types.append("email")
    if photo_media:
        sources.append("photos")
        media_types.extend(photo_media)
    columns = {str(row["name"]) for row in connection.execute("PRAGMA table_info(photo_items)").fetchall()}
    location_available = "location" in columns and bool(connection.execute(
        "SELECT 1 FROM photo_items WHERE location IS NOT NULL AND TRIM(location) != '' LIMIT 1"
    ).fetchone())
    return TimelineFilterOptions(tuple(sources), tuple(sorted(set(media_types))), location_available)


def _normalize_exif_timestamp(value: str) -> str:
    try:
        return datetime.strptime(value, "%Y:%m:%d %H:%M:%S").date().isoformat()
    except ValueError:
        return value


def _timeline_people(*values: str | None) -> tuple[list[str], list[str]]:
    addresses = getaddresses([value for value in values if value])
    people = set()
    display_names = set()
    for name, address in addresses:
        if name.strip():
            normalized_name = " ".join(name.split()).casefold()
            people.add(normalized_name)
            display_names.add(normalized_name)
        if address.strip():
            people.add(address.strip().casefold())
    return sorted(people), sorted(display_names)


def _identity(source: str, identity: str, media_type: str, digest: str | None) -> str:
    suffix = ["sha256", digest.lower()] if digest else ["identity", identity]
    return json.dumps([source, media_type, *suffix], separators=(",", ":"))


def _candidate(source: str, payload_text: str) -> str:
    """Normalize one catalog row and attach internal sort/dedup keys."""
    payload = json.loads(payload_text)
    row_id = int(payload["id"])
    if source == "gmail":
        identity = str(payload.get("gmail_id") or row_id)
        people, display_names = _timeline_people(
            payload.get("sender"), payload.get("recipients"), payload.get("cc"), payload.get("bcc")
        )
        evidence: list[dict[str, str]] = []
        if payload.get("message_date"):
            value = str(payload["message_date"])
            try:
                value = parsedate_to_datetime(value).isoformat()
            except (TypeError, ValueError, IndexError, OverflowError):
                pass
            evidence.append({
                "field": "message_date",
                "source": "email_date_header",
                "value": value,
                "confidence": "medium",
            })
        media_type = "email"
        record: dict[str, Any] = {
            "source": "gmail",
            "source_identity": identity,
            "source_ref": f"gmail://{identity}",
            "media_type": media_type,
            "timestamp_evidence": evidence,
            "title": str(payload.get("subject") or "(Sem assunto)"),
            "summary": str(payload.get("sender") or ""),
            "entities": people,
            "_display_names": display_names,
            "kind_label": "E-mail",
            "detail_url": f"/gmail/{row_id}",
        }
        digest_value = payload.get("raw_sha256")
    elif source == "photos":
        media_type = str(payload.get("media_type") or "photo")
        evidence = []
        for field, timestamp_source, confidence in (
            ("google_metadata_date", "google_metadata", "high"),
            ("exif_date", "exif", "medium"),
            ("creation_date", "photo_index", "low"),
        ):
            if not payload.get(field):
                continue
            raw_value = str(payload[field])
            value = _normalize_exif_timestamp(raw_value)
            if field == "creation_date" and value != raw_value:
                timestamp_source, confidence = "exif", "medium"
            evidence.append({
                "field": field,
                "source": timestamp_source,
                "value": value,
                "confidence": confidence,
            })
        record = {
            "source": "photos",
            "source_identity": str(row_id),
            "source_ref": f"photos://{row_id}",
            "media_type": media_type,
            "timestamp_evidence": evidence,
            "title": str(payload.get("filename") or f"Mídia {row_id}"),
            "summary": "",
            "kind_label": "Vídeo" if media_type == "video" else "Foto",
            "detail_url": f"/fotos/{row_id}",
        }
        if payload.get("location") is not None:
            record["location"] = str(payload["location"])
        digest_value = payload.get("sha256")
    else:
        raise ValueError("unsupported timeline source")

    digest = str(digest_value) if isinstance(digest_value, str) and _SHA256.fullmatch(digest_value) else None
    record["_dedupe_key"] = _identity(str(record["source"]), str(record["source_identity"]), media_type, digest)
    selected = _selected_evidence(record)
    if selected is None:
        record.update({
            "timestamp_value": None,
            "timestamp_precision": None,
            "timestamp_field": None,
            "timestamp_source": None,
            "timestamp_confidence": None,
            "_event_date": None,
            "_sort_key": None,
            "_evidence_rank": 0,
        })
    else:
        item, event_date, sort_datetime, precision = selected
        confidence = str(item["confidence"])
        sort_datetime = sort_datetime.astimezone(timezone.utc)
        record.update({
            "timestamp_value": item["value"],
            "timestamp_precision": precision,
            "timestamp_field": item["field"],
            "timestamp_source": item["source"],
            "timestamp_confidence": confidence,
            "_event_date": event_date.isoformat(),
            "_sort_key": sort_datetime.isoformat(timespec="microseconds"),
            "_evidence_rank": _CONFIDENCE_SCORE[confidence] * 2 + (1 if precision == "datetime" else 0),
        })
    return json.dumps(record, ensure_ascii=False, separators=(",", ":"), allow_nan=False)


def _location_column_exists(connection: sqlite3.Connection) -> bool:
    return any(str(row["name"]) == "location" for row in connection.execute("PRAGMA table_info(photo_items)").fetchall())


def query_timeline_page(
    connection: sqlite3.Connection,
    *,
    source: str | None = None,
    media_type: str | None = None,
    date_from: str | date | None = None,
    date_to: str | date | None = None,
    entity: str | None = None,
    location: str | None = None,
    page: int = 1,
    page_size: int = 20,
) -> TimelinePage:
    """Return one SQL-paged timeline result after deterministic deduplication."""
    if isinstance(page, bool) or not isinstance(page, int) or page < 1:
        raise ValueError("page must be a positive integer")
    if isinstance(page_size, bool) or not isinstance(page_size, int) or not 1 <= page_size <= 100:
        raise ValueError("page_size must be between 1 and 100")
    lower = _date_bound(date_from, "date_from")
    upper = _date_bound(date_to, "date_to")
    if lower is not None and upper is not None and lower > upper:
        raise ValueError("date_from must not be after date_to")
    location_available = _location_column_exists(connection)
    if location is not None and not location_available:
        raise ValueError("location filter is unavailable without location metadata")

    connection.create_function("timeline_candidate", 2, _candidate, deterministic=True)
    photo_location = "location" if location_available else "NULL"
    statement = f"""
        WITH source_rows AS MATERIALIZED (
            SELECT 'gmail' AS source, json_object(
                'id', id, 'gmail_id', gmail_id, 'subject', subject, 'sender', sender,
                'recipients', recipients, 'cc', cc, 'bcc', bcc, 'message_date', message_date,
                'raw_sha256', raw_sha256
            ) AS payload
            FROM gmail_messages
            UNION ALL
            SELECT 'photos' AS source, json_object(
                'id', id, 'filename', filename, 'media_type', media_type,
                'creation_date', creation_date, 'google_metadata_date', google_metadata_date,
                'exif_date', exif_date, 'sha256', sha256, 'location', {photo_location}
            ) AS payload
            FROM photo_items
        ), projected AS MATERIALIZED (
            SELECT timeline_candidate(source, payload) AS candidate FROM source_rows
        ), normalized AS MATERIALIZED (
            SELECT candidate,
                json_extract(candidate, '$._dedupe_key') AS dedupe_key,
                json_extract(candidate, '$.source') AS source,
                json_extract(candidate, '$.source_identity') AS source_identity,
                json_extract(candidate, '$.source_ref') AS source_ref,
                json_extract(candidate, '$.detail_url') AS detail_url,
                json_extract(candidate, '$.title') AS title,
                json_extract(candidate, '$.media_type') AS media_type,
                json_extract(candidate, '$._event_date') AS event_date,
                json_extract(candidate, '$._sort_key') AS sort_key,
                json_extract(candidate, '$._evidence_rank') AS evidence_rank,
                json_extract(candidate, '$.timestamp_field') AS timestamp_field,
                json_extract(candidate, '$.timestamp_source') AS timestamp_source,
                json_extract(candidate, '$.timestamp_value') AS timestamp_value
            FROM projected
        ), ranked AS (
            SELECT *,
                ROW_NUMBER() OVER (
                    PARTITION BY dedupe_key
                    ORDER BY evidence_rank DESC,
                        CASE WHEN evidence_rank = 0 THEN 1 ELSE 0 END,
                        timestamp_field, timestamp_source, timestamp_value,
                        source_identity, source_ref, candidate
                ) AS duplicate_rank,
                json_group_array(json_object(
                    'source_identity', source_identity,
                    'source_ref', source_ref,
                    'detail_url', detail_url,
                    'title', title
                )) OVER (
                    PARTITION BY dedupe_key
                    ORDER BY source_identity, source_ref
                    ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING
                ) AS duplicate_links
            FROM normalized
        ), filtered AS MATERIALIZED (
            SELECT json_remove(
                json_set(candidate, '$.duplicate_links', json(duplicate_links)),
                '$._dedupe_key', '$._event_date', '$._sort_key', '$._evidence_rank', '$._display_names'
            ) AS item,
                source, source_identity, source_ref, media_type, event_date, sort_key
            FROM ranked
            WHERE duplicate_rank = 1
                AND (:source IS NULL OR source = :source)
                AND (:media_type IS NULL OR media_type = :media_type)
                AND (:date_from IS NULL OR event_date >= :date_from)
                AND (:date_to IS NULL OR event_date <= :date_to)
                AND (
                    :entity IS NULL OR EXISTS (
                        SELECT 1 FROM json_each(candidate, '$.entities') AS entities
                        WHERE entities.type = 'text' AND entities.value = :entity
                    )
                    OR EXISTS (
                        SELECT 1 FROM json_each(candidate, '$._display_names') AS display_names
                        WHERE display_names.type = 'text' AND display_names.value = :display_name
                    )
                )
                AND (:location IS NULL OR json_extract(candidate, '$.location') = :location)
        ), total AS (
            SELECT COUNT(*) AS total FROM filtered
        ), page_rows AS MATERIALIZED (
            SELECT item, source, source_identity, source_ref, media_type, sort_key
            FROM filtered
            ORDER BY CASE WHEN sort_key IS NULL THEN 1 ELSE 0 END,
                sort_key, source, media_type, source_identity, source_ref
            LIMIT :page_size OFFSET :offset
        )
        SELECT page_rows.item, total.total
        FROM total LEFT JOIN page_rows ON 1 = 1
        ORDER BY CASE WHEN page_rows.sort_key IS NULL THEN 1 ELSE 0 END,
            page_rows.sort_key, page_rows.source, page_rows.media_type,
            page_rows.source_identity, page_rows.source_ref
    """
    rows = connection.execute(
        statement,
        {
            "source": source,
            "media_type": media_type,
            "date_from": lower.isoformat() if lower else None,
            "date_to": upper.isoformat() if upper else None,
            "entity": entity,
            "display_name": " ".join(entity.split()).casefold() if entity is not None else None,
            "location": location,
            "page_size": page_size,
            "offset": (page - 1) * page_size,
        },
    ).fetchall()
    total = int(rows[0]["total"]) if rows else 0
    items = tuple(json.loads(row["item"]) for row in rows if row["item"] is not None)
    return TimelinePage(items=items, total=total, page=page, page_size=page_size)
