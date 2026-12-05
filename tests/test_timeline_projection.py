from copy import deepcopy

import pytest

from localvault.timeline_projection import project_timeline


def candidate(source, identity, media_type, value=None, *, source_ref=None, evidence=None, entities=(), location=None):
    return {
        "source": source,
        "source_identity": identity,
        "source_ref": source_ref or f"{source}://{identity}",
        "media_type": media_type,
        "timestamp_evidence": evidence if evidence is not None else ([{
            "field": "created_at",
            "source": source,
            "value": value,
            "confidence": "high",
        }] if value is not None else []),
        "entities": list(entities),
        "location": location,
    }


def test_selects_best_timestamp_and_orders_gmail_photo_and_video_candidates():
    items = [
        candidate("photos", "photo-1", "photo", evidence=[
            {"field": "filename_date", "source": "filename", "value": "2020-01-01", "confidence": "low"},
            {"field": "taken_at", "source": "exif", "value": "2020-01-02T03:04:05+00:00", "confidence": "high"},
        ]),
        candidate("gmail", "message-1", "email", evidence=[
            {"field": "internal_date", "source": "gmail_api", "value": "2020-01-03T00:00:00Z", "confidence": "high"},
            {"field": "header_date", "source": "email_header", "value": "2019-12-31T23:00:00Z", "confidence": "medium"},
        ]),
        candidate("photos", "video-1", "video", "2020-01-02T03:04:05+00:00"),
    ]

    result = project_timeline(items)

    assert [item["source_identity"] for item in result.items] == ["photo-1", "video-1", "message-1"]
    photo = result.items[0]
    assert photo["timestamp_value"] == "2020-01-02T03:04:05+00:00"
    assert (photo["timestamp_field"], photo["timestamp_source"], photo["timestamp_confidence"]) == (
        "taken_at", "exif", "high"
    )
    assert photo["source_ref"] == "photos://photo-1"


def test_projects_available_sources_when_video_archive_is_absent():
    items = [
        candidate("photos", "photo-1", "photo", "2020-01-02T00:00:00Z"),
        candidate("gmail", "message-1", "email", "2020-01-01T00:00:00Z"),
    ]

    result = project_timeline(items)

    assert [(item["source"], item["source_identity"]) for item in result.items] == [
        ("gmail", "message-1"), ("photos", "photo-1")
    ]
    assert result.total == 2


def test_preserves_date_only_precision_and_leaves_invalid_or_missing_evidence_undated():
    items = [
        candidate("photos", "date-only", "photo", evidence=[
            {"field": "takeout_date", "source": "sidecar", "value": "2020-02-03", "confidence": "medium"}
        ]),
        candidate("gmail", "ambiguous", "email", evidence=[
            {"field": "date", "source": "header", "value": "03/04/2020", "confidence": "high"}
        ]),
        candidate("photos", "missing", "video"),
        candidate("photos", "naive-datetime", "photo", evidence=[
            {"field": "created_at", "source": "metadata", "value": "2020-02-02T12:30:00", "confidence": "high"}
        ]),
    ]

    result = project_timeline(items)

    assert [item["source_identity"] for item in result.items] == ["date-only", "ambiguous", "naive-datetime", "missing"]
    assert result.items[0]["timestamp_value"] == "2020-02-03"
    assert result.items[0]["timestamp_precision"] == "date"
    assert result.items[0]["timestamp_confidence"] == "medium"
    for item in result.items[1:]:
        assert item["timestamp_value"] is None
        assert item["timestamp_precision"] is None
        assert item["timestamp_confidence"] is None


def test_deduplicates_only_by_source_and_source_identity():
    items = [
        candidate("gmail", "message-1", "email", "2020-01-01T00:00:00Z"),
        candidate("gmail", "message-1", "email", "2020-01-01T00:00:00Z"),
        candidate("gmail", "message-2", "email", "2020-01-01T00:00:00Z"),
        candidate("photos", "message-1", "photo", "2020-01-01T00:00:00Z"),
    ]

    result = project_timeline(items)

    assert [(item["source"], item["source_identity"]) for item in result.items] == [
        ("gmail", "message-1"), ("gmail", "message-2"), ("photos", "message-1")
    ]
    assert len(result.items) == 3


def test_conflicting_duplicate_representations_have_an_order_independent_winner():
    later = candidate("photos", "photo-1", "photo", "2020-01-02T00:00:00Z")
    earlier = candidate("photos", "photo-1", "photo", "2020-01-01T00:00:00Z")

    forward = project_timeline([later, earlier])
    reverse = project_timeline([earlier, later])

    assert forward.items == reverse.items
    assert forward.total == reverse.total == 1
    assert forward.items[0]["timestamp_value"] == "2020-01-01T00:00:00Z"


def test_source_media_date_entity_and_location_filters_are_applied_before_paging():
    items = [
        candidate("gmail", "mail-a", "email", "2020-01-02T00:00:00Z", entities=("Alice",), location="Rome"),
        candidate("photos", "photo-a", "photo", "2020-01-03T00:00:00Z", entities=("Alice",), location="Rome"),
        candidate("photos", "video-a", "video", "2020-01-04T00:00:00Z", entities=("Alice",), location="Rome"),
        candidate("photos", "photo-b", "photo", "2020-01-05T00:00:00Z", entities=("Bob",), location="Paris"),
    ]

    result = project_timeline(
        items, source="photos", media_type="photo", date_from="2020-01-03", date_to="2020-01-05",
        entity="Alice", location="Rome"
    )

    assert [item["source_identity"] for item in result.items] == ["photo-a"]
    assert result.total == 1


def test_pagination_has_stable_boundaries_independent_of_input_order():
    items = [candidate("photos", f"item-{number}", "photo", f"2020-01-0{number}T00:00:00Z") for number in (4, 1, 3, 2)]

    first = project_timeline(items, page=1, page_size=2)
    second = project_timeline(list(reversed(items)), page=1, page_size=2)
    last = project_timeline(items, page=2, page_size=2)

    assert [item["source_identity"] for item in first.items] == ["item-1", "item-2"]
    assert [item["source_identity"] for item in second.items] == ["item-1", "item-2"]
    assert [item["source_identity"] for item in last.items] == ["item-3", "item-4"]
    assert (last.total, last.page, last.page_size) == (4, 2, 2)


@pytest.mark.parametrize("kwargs", [{"page": 0}, {"page_size": 0}, {"page_size": 101}])
def test_rejects_out_of_bounds_pagination(kwargs):
    with pytest.raises(ValueError):
        project_timeline([], **kwargs)


def test_projection_does_not_mutate_candidate_records():
    items = [candidate("gmail", "message-1", "email", "2020-01-01T00:00:00Z")]
    original = deepcopy(items)

    project_timeline(items)

    assert items == original
