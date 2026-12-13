import json
from pathlib import Path

from PIL import Image

from localvault import photos
from localvault.photo_metadata import (
    extract_photo_metadata,
    match_takeout_sidecar,
    match_takeout_sidecars,
)


def _jpeg(path: Path, *, offset: str | None = "+05:30") -> None:
    image = Image.new("RGB", (8, 6), color="red")
    exif = Image.Exif()
    exif[306] = "2024:01:02 03:04:05"
    exif[36867] = "2024:01:02 03:04:05"
    exif[271] = "Canon"
    exif[272] = "EOS R5"
    if offset:
        exif[36881] = offset
    image.save(path, format="JPEG", exif=exif)


def test_takeout_duplicate_index_sidecar_matches_its_media_name(tmp_path: Path):
    media = tmp_path / "2025-04-28(3516).jpg"
    sidecar = tmp_path / "2025-04-28.jpg.supplemental-metadata(3516).json"
    _jpeg(media)
    sidecar.write_text(json.dumps({"title": media.name, "photoTakenTime": {"timestamp": "1600000000"}}))

    match = match_takeout_sidecar(media)
    assert match.path == sidecar
    assert match.ambiguous is False


def test_unmatched_sidecar_title_is_used_as_a_fallback(tmp_path: Path):
    media = tmp_path / "photo.jpg"
    sidecar = tmp_path / "supplemental-export.json"
    _jpeg(media)
    sidecar.write_text(json.dumps({"title": media.name, "photoTakenTime": {"timestamp": "1600000000"}}))

    match = match_takeout_sidecar(media)

    assert match.path == sidecar
    assert match.ambiguous is False


def test_ambiguous_takeout_sidecars_are_not_guessed(tmp_path: Path):
    media = tmp_path / "photo.jpg"
    _jpeg(media)
    first = tmp_path / "photo.jpg.supplemental-metadata.json"
    second = tmp_path / "photo.jpg.supplemental-metadata(1).json"
    for sidecar in (first, second):
        sidecar.write_text(json.dumps({"title": media.name, "photoTakenTime": {"timestamp": "1600000000"}}))

    match = match_takeout_sidecar(media)
    assert match.path is None
    assert match.ambiguous is True


def test_stem_only_sidecar_is_ambiguous_when_multiple_media_claim_it(tmp_path: Path):
    jpg = tmp_path / "photo.jpg"
    png = tmp_path / "photo.png"
    sidecar = tmp_path / "photo.json"
    sidecar.write_text(json.dumps({"photoTakenTime": {"timestamp": "1600000000"}}), encoding="utf-8")

    matches = match_takeout_sidecars((jpg, png), (sidecar,))

    assert matches[jpg].path is None and matches[jpg].ambiguous
    assert matches[png].path is None and matches[png].ambiguous


def test_duplicate_filenames_only_match_sidecars_in_the_same_directory(tmp_path: Path):
    first_dir = tmp_path / "Album A"
    second_dir = tmp_path / "Album B"
    first_dir.mkdir()
    second_dir.mkdir()
    first_media = first_dir / "photo.jpg"
    second_media = second_dir / "photo.jpg"
    sidecar = first_dir / "photo.jpg.json"
    sidecar.write_text(json.dumps({"title": "photo.jpg", "photoTakenTime": {"timestamp": "1600000000"}}))

    matches = match_takeout_sidecars((first_media, second_media), (sidecar,))

    assert matches[first_media].path == sidecar
    assert matches[first_media].ambiguous is False
    assert matches[second_media].path is None
    assert matches[second_media].ambiguous is False

    fallback_first = first_dir / "fallback.jpg"
    fallback_second = second_dir / "fallback.jpg"
    fallback_sidecar = first_dir / "export.json"
    fallback_sidecar.write_text(json.dumps({"title": fallback_first.name}))
    fallback_matches = match_takeout_sidecars(
        (fallback_first, fallback_second), (fallback_sidecar,),
    )

    assert fallback_matches[fallback_first].path == fallback_sidecar
    assert fallback_matches[fallback_second].path is None


def test_takeout_creation_time_is_not_misreported_as_capture_time():
    assert photos._google_date({"creationTime": {"timestamp": "1700000000"}}) is None


def test_capture_provenance_keeps_takeout_exif_and_creation_times_distinct(tmp_path: Path):
    media = tmp_path / "photo.jpg"
    sidecar = tmp_path / "photo.jpg.json"
    _jpeg(media)
    sidecar.write_text(json.dumps({
        "photoTakenTime": {"timestamp": "1600000000"},
        "creationTime": {"timestamp": "1700000000"},
        "geoDataExif": {"latitude": 37.421998, "longitude": -122.084},
    }))

    metadata = extract_photo_metadata(media, sidecar)
    assert metadata.capture_time == "2020-09-13T12:26:40+00:00"
    assert metadata.capture_time_source == "takeout_photo_taken_time"
    assert metadata.exif_date == "2024-01-02T03:04:05+05:30"
    assert metadata.takeout_creation_time == "2023-11-14T22:13:20+00:00"
    assert metadata.capture_time_conflict is True
    assert metadata.camera == "Canon EOS R5"
    assert metadata.location == "37.421998,-122.084000"


def test_exif_timestamp_without_offset_stays_naive(tmp_path: Path):
    media = tmp_path / "photo.jpg"
    _jpeg(media, offset=None)

    metadata = extract_photo_metadata(media, None)
    assert metadata.capture_time == "2024-01-02T03:04:05"
    assert metadata.capture_time_source == "exif_datetime_original"
    assert metadata.exif_date == "2024-01-02T03:04:05"


def test_equivalent_zoned_capture_sources_are_not_reported_as_conflicting(tmp_path: Path):
    media = tmp_path / "photo.jpg"
    sidecar = tmp_path / "photo.jpg.json"
    _jpeg(media)
    sidecar.write_text(json.dumps({"photoTakenTime": {"timestamp": "1704144845"}}), encoding="utf-8")
    from localvault.photo_metadata import extract_photo_metadata

    metadata = extract_photo_metadata(media, sidecar)

    assert metadata.capture_time_conflict is False


def test_negative_zero_exif_offset_is_preserved_as_unknown(tmp_path: Path):
    media = tmp_path / "photo.jpg"
    _jpeg(media, offset="-00:00")
    from localvault.photo_metadata import extract_photo_metadata

    metadata = extract_photo_metadata(media, None)

    assert metadata.capture_time == "2024-01-02T03:04:05-00:00"


def test_corrupt_media_does_not_abort_takeout_metadata_read(tmp_path: Path):
    media = tmp_path / "broken.jpg"
    sidecar = tmp_path / "broken.jpg.json"
    media.write_bytes(b"not an image")
    sidecar.write_text(json.dumps({"photoTakenTime": {"timestamp": "1600000000"}}), encoding="utf-8")

    metadata = extract_photo_metadata(media, sidecar)

    assert metadata.capture_time == "2020-09-13T12:26:40+00:00"
    assert metadata.width is None
    assert metadata.height is None
    assert metadata.camera is None
