"""Deterministic, in-memory projection for already-normalized source records.

Records must be JSON-compatible mappings with ``source``, ``source_identity``,
``source_ref`` and ``media_type``. Timestamp evidence is a list of ISO date or
timezone-aware ISO datetime values. The projection performs no I/O and does not
infer dates. Duplicate identity is the pair ``(source, source_identity)``; when
conflicting representations share that identity, the lexically smallest
canonical JSON record wins, independent of input order.
"""

from __future__ import annotations

import json
import re
from dataclasses import dataclass
from datetime import date, datetime, time, timezone
from typing import Any, Iterable, Mapping


_CONFIDENCE_ORDER = {"high": 0, "medium": 1, "low": 2}
_DATE_TEXT = re.compile(r"^\d{4}-\d{2}-\d{2}$")


@dataclass(frozen=True)
class TimelinePage:
    """One stable page of projected records."""

    items: tuple[dict[str, Any], ...]
    total: int
    page: int
    page_size: int


def _parse_timestamp(value: Any) -> tuple[date | datetime, str] | None:
    if not isinstance(value, str):
        return None
    if _DATE_TEXT.fullmatch(value):
        try:
            parsed_date = date.fromisoformat(value)
        except ValueError:
            return None
        return (parsed_date, "date") if parsed_date.isoformat() == value else None

    if "T" not in value:
        return None
    try:
        parsed_datetime = datetime.fromisoformat(value[:-1] + "+00:00" if value.endswith("Z") else value)
    except ValueError:
        return None
    if parsed_datetime.tzinfo is None or parsed_datetime.utcoffset() is None:
        return None
    return parsed_datetime, "datetime"


def _date_bound(value: str | date | None, name: str) -> date | None:
    if value is None:
        return None
    if isinstance(value, datetime):
        raise ValueError(f"{name} must be a date, not a datetime")
    if isinstance(value, date):
        return value
    if isinstance(value, str) and _DATE_TEXT.fullmatch(value):
        try:
            return date.fromisoformat(value)
        except ValueError:
            pass
    raise ValueError(f"{name} must be an ISO date")


def _selected_evidence(record: Mapping[str, Any]) -> tuple[dict[str, Any], date, datetime, str] | None:
    evidence = record.get("timestamp_evidence")
    if not isinstance(evidence, (list, tuple)):
        return None

    valid: list[tuple[tuple[int, int, str, str, str], dict[str, Any], date, datetime, str]] = []
    for item in evidence:
        if not isinstance(item, Mapping):
            continue
        field = item.get("field")
        source = item.get("source")
        confidence = item.get("confidence")
        parsed = _parse_timestamp(item.get("value"))
        if not isinstance(field, str) or not field or not isinstance(source, str) or not source:
            continue
        if not isinstance(confidence, str) or confidence not in _CONFIDENCE_ORDER or parsed is None:
            continue
        value, precision = parsed
        event_date = value.date() if isinstance(value, datetime) else value
        # A date-only value sorts as a day bucket; no clock value is exposed or inferred.
        sort_datetime = value.astimezone(timezone.utc) if isinstance(value, datetime) else datetime.combine(
            value, time.min, tzinfo=timezone.utc
        )
        item_copy = dict(item)
        key = (
            _CONFIDENCE_ORDER[confidence],
            0 if precision == "datetime" else 1,
            field,
            source,
            str(item["value"]),
        )
        valid.append((key, item_copy, event_date, sort_datetime, precision))

    if not valid:
        return None
    _, selected, event_date, sort_datetime, precision = min(valid, key=lambda entry: entry[0])
    return selected, event_date, sort_datetime, precision


def _canonical(record: Mapping[str, Any]) -> str:
    try:
        return json.dumps(dict(record), sort_keys=True, ensure_ascii=False, separators=(",", ":"), allow_nan=False)
    except (TypeError, ValueError) as exc:
        raise ValueError("timeline candidates must contain JSON-compatible values") from exc


def _identity(record: Mapping[str, Any]) -> tuple[str, str]:
    source = record.get("source")
    identity = record.get("source_identity")
    source_ref = record.get("source_ref")
    media_type = record.get("media_type")
    if not all(isinstance(value, str) and value for value in (source, identity, source_ref, media_type)):
        raise ValueError("each candidate requires non-empty source, source_identity, source_ref, and media_type")
    return source, identity


def project_timeline(
    candidates: Iterable[Mapping[str, Any]],
    *,
    source: str | None = None,
    media_type: str | None = None,
    date_from: str | date | None = None,
    date_to: str | date | None = None,
    entity: str | None = None,
    location: str | None = None,
    page: int = 1,
    page_size: int = 50,
) -> TimelinePage:
    """Project normalized candidate records into a deterministic, paged timeline.

    Confidence ranks ahead of precision when choosing evidence; ties prefer a
    datetime, then lexical field, source, and value. Dated records sort by UTC
    instant (date-only records use a day bucket), with undated records last.
    Filters use exact source/media/entity/location matches and inclusive dates
    taken from the selected evidence's written calendar date.
    """

    if isinstance(page, bool) or not isinstance(page, int) or page < 1:
        raise ValueError("page must be a positive integer")
    if isinstance(page_size, bool) or not isinstance(page_size, int) or not 1 <= page_size <= 100:
        raise ValueError("page_size must be between 1 and 100")
    lower = _date_bound(date_from, "date_from")
    upper = _date_bound(date_to, "date_to")
    if lower is not None and upper is not None and lower > upper:
        raise ValueError("date_from must not be after date_to")

    unique: dict[tuple[str, str], tuple[str, Mapping[str, Any]]] = {}
    for candidate in candidates:
        if not isinstance(candidate, Mapping):
            raise ValueError("each candidate must be a mapping")
        identity = _identity(candidate)
        canonical = _canonical(candidate)
        previous = unique.get(identity)
        if previous is None or canonical < previous[0]:
            unique[identity] = (canonical, candidate)

    projected: list[tuple[tuple[Any, ...], dict[str, Any]]] = []
    for (candidate_source, source_identity), (_, record) in unique.items():
        if source is not None and candidate_source != source:
            continue
        if media_type is not None and record["media_type"] != media_type:
            continue
        entities = record.get("entities", ())
        if entity is not None and (not isinstance(entities, (list, tuple)) or entity not in entities):
            continue
        if location is not None and record.get("location") != location:
            continue

        selected = _selected_evidence(record)
        if selected is None:
            if lower is not None or upper is not None:
                continue
            event_date = None
            sort_datetime = None
            timestamp_fields: dict[str, Any] = {
                "timestamp_value": None,
                "timestamp_precision": None,
                "timestamp_field": None,
                "timestamp_source": None,
                "timestamp_confidence": None,
            }
        else:
            evidence, event_date, sort_datetime, precision = selected
            if lower is not None and event_date < lower or upper is not None and event_date > upper:
                continue
            timestamp_fields = {
                "timestamp_value": evidence["value"],
                "timestamp_precision": precision,
                "timestamp_field": evidence["field"],
                "timestamp_source": evidence["source"],
                "timestamp_confidence": evidence["confidence"],
            }

        projected_record = dict(record)
        projected_record.update(timestamp_fields)
        stable_tail = (candidate_source, record["media_type"], source_identity, record["source_ref"])
        if sort_datetime is None:
            sort_key = (1, datetime.max.replace(tzinfo=timezone.utc), *stable_tail)
        else:
            sort_key = (0, sort_datetime, *stable_tail)
        projected.append((sort_key, projected_record))

    projected.sort(key=lambda entry: entry[0])
    start = (page - 1) * page_size
    return TimelinePage(
        items=tuple(item for _, item in projected[start:start + page_size]),
        total=len(projected),
        page=page,
        page_size=page_size,
    )
