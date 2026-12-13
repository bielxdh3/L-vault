"""Photo metadata extraction and filter query contracts."""

from __future__ import annotations

import json
import math
import re
import sqlite3
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterable

from PIL import ExifTags, Image

_DUPLICATE_INDEX = re.compile(r"^(?P<base>.*)\((?P<index>\d+)\)$")
_VALID_OFFSET = re.compile(r"^[+-](?:0\d|1[0-4]):[0-5]\d$")
_MEDIA_FIELDS = (
    "id", "filename", "media_type", "file_size", "mime_type", "creation_date",
    "capture_time", "capture_time_source", "capture_time_conflict", "takeout_creation_time",
    "exif_date", "google_metadata_date", "imported_at", "camera", "location",
)


@dataclass(frozen=True)
class SidecarMatch:
    path: Path | None
    ambiguous: bool = False


@dataclass(frozen=True)
class PhotoMetadata:
    capture_time: str | None
    capture_time_source: str | None
    takeout_creation_time: str | None
    exif_date: str | None
    google_metadata_date: str | None
    capture_time_conflict: bool
    camera: str | None
    location: str | None
    width: int | None
    height: int | None


@dataclass(frozen=True)
class PhotoFilterOptions:
    cameras: tuple[str, ...]
    locations: tuple[str, ...]
    camera_available: bool
    location_available: bool


@dataclass(frozen=True)
class PhotoPage:
    items: tuple[dict[str, Any], ...]
    total: int
    page: int
    page_size: int


def match_takeout_sidecar(media_path: Path, candidates: Iterable[Path] | None = None) -> SidecarMatch:
    """Find one adjacent Takeout sidecar; return ambiguity instead of guessing."""
    sidecars = tuple(
        path for path in (candidates if candidates is not None else media_path.parent.glob("*.json"))
        if path.suffix.casefold() == ".json"
    )
    return match_takeout_sidecars((media_path,), sidecars)[media_path]


def match_takeout_sidecars(media_paths: Iterable[Path], candidates: Iterable[Path]) -> dict[Path, SidecarMatch]:
    """Match by adjacent names first and parse only unclaimed sidecars as fallback."""
    media_paths = tuple(media_paths)
    sidecars = tuple(path for path in candidates if path.suffix.casefold() == ".json")
    sidecars_by_parent: dict[Path, list[Path]] = {}
    for sidecar in sidecars:
        sidecars_by_parent.setdefault(sidecar.parent, []).append(sidecar)
    indexes_by_parent = {
        parent: _sidecar_index(tuple(paths)) for parent, paths in sidecars_by_parent.items()
    }
    matches = {
        media: _match_takeout_sidecar(media, *indexes_by_parent.get(media.parent, ({}, {})))
        for media in media_paths
    }
    used = {match.path for match in matches.values() if match.path is not None}
    titles_by_parent = {
        parent: _sidecar_titles(tuple(path for path in paths if path not in used))
        for parent, paths in sidecars_by_parent.items()
    }
    for media, match in matches.items():
        if match.ambiguous:
            continue
        titles = titles_by_parent.get(media.parent, {})
        candidates_for_media = set(titles.get(media.name.casefold(), ()))
        if match.path is not None:
            candidates_for_media.add(match.path)
        if len(candidates_for_media) > 1:
            matches[media] = SidecarMatch(None, ambiguous=True)
        elif candidates_for_media:
            matches[media] = SidecarMatch(next(iter(candidates_for_media)))
    owners: dict[Path, list[Path]] = {}
    for media, match in matches.items():
        if match.path:
            owners.setdefault(match.path, []).append(media)
    for sidecar, claimed in owners.items():
        if len(claimed) > 1:
            for media in claimed:
                matches[media] = SidecarMatch(None, ambiguous=True)
    return matches


def _match_takeout_sidecar(
    media_path: Path,
    names: dict[str, tuple[Path, ...]],
    asymmetric: dict[tuple[str, str], tuple[Path, ...]],
) -> SidecarMatch:
    expected_names = {
        f"{media_path.name}.json".casefold(),
        f"{media_path.stem}.json".casefold(),
        f"{media_path.name}.supplemental-metadata.json".casefold(),
    }
    matches = {path for name in expected_names for path in names.get(name, ())}

    duplicate = _DUPLICATE_INDEX.fullmatch(media_path.stem)
    if duplicate:
        key = (f"{duplicate.group('base')}{media_path.suffix}".casefold(), duplicate.group("index"))
        matches.update(asymmetric.get(key, ()))

    if len(matches) > 1:
        return SidecarMatch(None, ambiguous=True)
    return SidecarMatch(next(iter(matches)) if matches else None)


def extract_photo_metadata(media_path: Path, sidecar_path: Path | None) -> PhotoMetadata:
    """Read metadata without changing either the media file or its sidecar."""
    sidecar = _read_json(sidecar_path)
    try:
        with Image.open(media_path) as image:
            width, height = image.size
            exif = image.getexif()
            root = _named_tags(exif)
            exif_ifd = _named_tags(exif.get_ifd(ExifTags.IFD.Exif))
            gps_ifd = exif.get_ifd(ExifTags.IFD.GPSInfo)
            gps = {ExifTags.GPSTAGS.get(key, key): value for key, value in gps_ifd.items()}
    except Exception:
        width = height = None
        root = exif_ifd = gps = {}

    original = _exif_datetime(
        exif_ifd.get("DateTimeOriginal") or root.get("DateTimeOriginal"),
        exif_ifd.get("OffsetTimeOriginal") or root.get("OffsetTimeOriginal"),
    )
    fallback_exif = _exif_datetime(root.get("DateTime"), root.get("OffsetTime"))
    google_capture = _takeout_time(sidecar.get("photoTakenTime"))
    takeout_creation = _takeout_time(sidecar.get("creationTime"))

    if google_capture:
        capture_time, capture_source = google_capture, "takeout_photo_taken_time"
    elif original:
        capture_time, capture_source = original, "exif_datetime_original"
    elif fallback_exif:
        capture_time, capture_source = fallback_exif, "exif_datetime"
    else:
        capture_time = capture_source = None

    capture_evidence = [value for value in (google_capture, original) if value]
    if not original and fallback_exif:
        capture_evidence.append(fallback_exif)
    camera = " ".join(
        part for part in (_clean_text(root.get("Make")), _clean_text(root.get("Model"))) if part
    ) or None
    location = (
        _coordinates(sidecar.get("geoDataExif"))
        or _coordinates_from_exif(gps)
        or _coordinates(sidecar.get("geoData"))
    )
    return PhotoMetadata(
        capture_time=capture_time,
        capture_time_source=capture_source,
        takeout_creation_time=takeout_creation,
        exif_date=original or fallback_exif,
        google_metadata_date=google_capture,
        capture_time_conflict=_capture_evidence_conflicts(capture_evidence),
        camera=camera,
        location=location,
        width=width,
        height=height,
    )


def photo_filter_options(connection: sqlite3.Connection) -> PhotoFilterOptions:
    columns = {str(row["name"]) for row in connection.execute("PRAGMA table_info(photo_items)")}
    cameras = _distinct_values(connection, "camera") if "camera" in columns else ()
    locations = _distinct_values(connection, "location") if "location" in columns else ()
    return PhotoFilterOptions(
        cameras=cameras,
        locations=locations,
        camera_available=bool(cameras),
        location_available=bool(locations),
    )


def photo_filter_clauses(
    connection: sqlite3.Connection,
    *,
    camera: str | None = None,
    location: str | None = None,
) -> tuple[tuple[str, ...], tuple[str, ...]]:
    columns = {str(row["name"]) for row in connection.execute("PRAGMA table_info(photo_items)")}
    filters: list[str] = []
    params: list[str] = []
    for column, value in (("camera", camera), ("location", location)):
        value = value.strip() if isinstance(value, str) else value
        if value is None or value == "":
            continue
        if not isinstance(value, str):
            raise ValueError(f"{column} filter must be text")
        if column not in columns:
            raise ValueError(f"{column} filter is unavailable without catalog {column} metadata")
        filters.append(f"{column} = ?")
        params.append(value)
    return tuple(filters), tuple(params)


def query_photo_page(
    connection: sqlite3.Connection,
    *,
    camera: str | None = None,
    location: str | None = None,
    page: int = 1,
    page_size: int = 80,
) -> PhotoPage:
    if isinstance(page, bool) or not isinstance(page, int) or page < 1:
        raise ValueError("page must be a positive integer")
    if isinstance(page_size, bool) or not isinstance(page_size, int) or not 1 <= page_size <= 100:
        raise ValueError("page_size must be between 1 and 100")

    filters, params = photo_filter_clauses(connection, camera=camera, location=location)
    where = f" WHERE {' AND '.join(filters)}" if filters else ""
    total = int(connection.execute(f"SELECT COUNT(*) FROM photo_items{where}", params).fetchone()[0])
    rows = connection.execute(
        f"""SELECT {', '.join(_MEDIA_FIELDS)} FROM photo_items{where}
            ORDER BY COALESCE(capture_time, creation_date, imported_at) DESC, id ASC
            LIMIT ? OFFSET ?""",
        (*params, page_size, (page - 1) * page_size),
    ).fetchall()
    return PhotoPage(tuple(dict(row) for row in rows), total, page, page_size)


def _read_json(path: Path | None) -> dict[str, Any]:
    if not path:
        return {}
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
        return payload if isinstance(payload, dict) else {}
    except (OSError, UnicodeError, json.JSONDecodeError):
        return {}


def _sidecar_index(
    sidecars: tuple[Path, ...],
) -> tuple[dict[str, tuple[Path, ...]], dict[tuple[str, str], tuple[Path, ...]]]:
    names: dict[str, list[Path]] = {}
    asymmetric: dict[tuple[str, str], list[Path]] = {}
    suffix_pattern = re.compile(r"^(?P<media>.+\.[^.]+)\.supp.*\((?P<index>\d+)\)\.json$")
    for sidecar in sidecars:
        folded_name = sidecar.name.casefold()
        names.setdefault(folded_name, []).append(sidecar)
        suffix_match = suffix_pattern.fullmatch(folded_name)
        if suffix_match:
            key = (suffix_match.group("media"), suffix_match.group("index"))
            asymmetric.setdefault(key, []).append(sidecar)
    return (
        {name: tuple(paths) for name, paths in names.items()},
        {key: tuple(paths) for key, paths in asymmetric.items()},
    )


def _sidecar_titles(sidecars: tuple[Path, ...]) -> dict[str, tuple[Path, ...]]:
    titles: dict[str, list[Path]] = {}
    for sidecar in sidecars:
        title = _read_json(sidecar).get("title")
        if isinstance(title, str):
            name = Path(title.replace("\\", "/")).name.casefold()
            titles.setdefault(name, []).append(sidecar)
    return {name: tuple(paths) for name, paths in titles.items()}


def _named_tags(exif: Any) -> dict[str, Any]:
    return {ExifTags.TAGS.get(key, key): value for key, value in exif.items()}


def _clean_text(value: Any) -> str | None:
    if isinstance(value, bytes):
        value = value.decode("utf-8", "replace")
    cleaned = " ".join(str(value).split()) if value is not None else ""
    return cleaned or None


def _takeout_time(value: Any) -> str | None:
    if not isinstance(value, dict):
        return None
    raw = value.get("timestamp")
    try:
        parsed = datetime.fromtimestamp(float(raw), timezone.utc)
    except (TypeError, ValueError, OverflowError, OSError):
        return None
    return parsed.isoformat(timespec="seconds")


def _exif_datetime(value: Any, offset: Any) -> str | None:
    raw = _clean_text(value)
    if not raw:
        return None
    try:
        parsed = datetime.strptime(raw, "%Y:%m:%d %H:%M:%S")
    except ValueError:
        return None
    tz = _clean_text(offset)
    if tz and _VALID_OFFSET.fullmatch(tz):
        if tz == "-00:00":
            return f"{parsed.isoformat(timespec='seconds')}{tz}"
        try:
            parsed = parsed.replace(tzinfo=datetime.fromisoformat(f"2000-01-01T00:00:00{tz}").tzinfo)
        except ValueError:
            pass
    return parsed.isoformat(timespec="seconds")


def _capture_evidence_conflicts(values: list[str]) -> bool:
    parsed: list[tuple[bool, datetime]] = []
    for value in values:
        unknown_offset = value.endswith("-00:00")
        text = value[:-6] if unknown_offset else value
        try:
            value_datetime = datetime.fromisoformat(text)
        except ValueError:
            return True
        if value_datetime.tzinfo is not None and not unknown_offset:
            value_datetime = value_datetime.astimezone(timezone.utc).replace(tzinfo=None)
            parsed.append((True, value_datetime))
        else:
            parsed.append((False, value_datetime.replace(tzinfo=None)))
    if not parsed:
        return False
    first_awareness, first_value = parsed[0]
    return any(awareness != first_awareness or value != first_value for awareness, value in parsed[1:])


def _coordinates(value: Any) -> str | None:
    if not isinstance(value, dict):
        return None
    try:
        latitude = float(value["latitude"])
        longitude = float(value["longitude"])
    except (KeyError, TypeError, ValueError):
        return None
    return _format_coordinates(latitude, longitude)


def _coordinates_from_exif(gps: dict[str, Any]) -> str | None:
    try:
        latitude = _degrees(gps["GPSLatitude"])
        longitude = _degrees(gps["GPSLongitude"])
        if (_clean_text(gps.get("GPSLatitudeRef")) or "N").upper() == "S":
            latitude = -latitude
        if (_clean_text(gps.get("GPSLongitudeRef")) or "E").upper() == "W":
            longitude = -longitude
    except (KeyError, TypeError, ValueError, ZeroDivisionError):
        return None
    return _format_coordinates(latitude, longitude)


def _degrees(value: Any) -> float:
    if len(value) != 3:
        raise ValueError("invalid GPS coordinate")
    return float(value[0]) + float(value[1]) / 60 + float(value[2]) / 3600


def _format_coordinates(latitude: float, longitude: float) -> str | None:
    if not math.isfinite(latitude) or not math.isfinite(longitude):
        return None
    if not -90 <= latitude <= 90 or not -180 <= longitude <= 180:
        return None
    return f"{latitude:.6f},{longitude:.6f}"


def _distinct_values(connection: sqlite3.Connection, column: str) -> tuple[str, ...]:
    # The column names come only from this closed internal set.
    if column not in {"camera", "location"}:
        raise ValueError("unsupported metadata filter")
    rows = connection.execute(
        f"SELECT DISTINCT TRIM({column}) AS value FROM photo_items "
        f"WHERE {column} IS NOT NULL AND TRIM({column}) != '' ORDER BY value COLLATE NOCASE, value"
    ).fetchall()
    return tuple(str(row["value"]) for row in rows)
