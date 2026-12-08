from __future__ import annotations

import re
from pathlib import Path
from urllib.parse import urlparse, parse_qs

from fastapi.testclient import TestClient

from localvault import db
from localvault.auth import set_password
from localvault.config import ensure_directories
from localvault.viewer import create_app


def _client(tmp_path: Path) -> tuple[TestClient, object]:
    paths = ensure_directories(tmp_path / "vault")
    db.init_db(paths.db)
    set_password(paths.root, "test-password")
    client = TestClient(create_app(paths.root))
    client.post("/login", data={"password": "test-password"})
    return client, paths


def test_gallery_pages_are_stable_bounded_and_preserve_filters(tmp_path: Path):
    client, paths = _client(tmp_path)
    with db.connect(paths.db) as conn:
        for number in range(83):
            conn.execute(
                """INSERT INTO photo_items (filename, path, media_type, creation_date, album)
                   VALUES (?, ?, 'photo', ?, ?)""",
                (f"match-{number:03}.jpg", f"{tmp_path}/match-{number:03}.jpg", "2024-05-01", "Trip"),
            )
        conn.execute(
            """INSERT INTO photo_items (filename, path, media_type, creation_date, album)
               VALUES ('excluded.jpg', ?, 'photo', '2024-05-01', 'Other')""",
            (str(tmp_path / "excluded.jpg"),),
        )

    filters = {
        "q": "match",
        "media_type": "photo",
        "album": "Trip",
        "date_from": "2024-05-01",
        "date_to": "2024-05-31",
        "sort": "date_desc",
        "layout": "three",
    }
    first = client.get("/fotos", params=filters)
    first_ids = [int(value) for value in re.findall(r'id="item-(\d+)"', first.text)]

    assert first.status_code == 200
    assert len(first_ids) == 80
    assert 'data-gallery-total="83"' in first.text
    assert 'data-gallery-page="1"' in first.text
    next_href = re.search(r'<a[^>]*data-gallery-load-next[^>]*href="([^"]+)"', first.text)
    assert next_href is not None
    next_query = parse_qs(urlparse(next_href.group(1).replace("&amp;", "&")).query)
    assert next_query == {**{key: [value] for key, value in filters.items()}, "page": ["2"]}

    second = client.get(next_href.group(1).replace("&amp;", "&"))
    second_ids = [int(value) for value in re.findall(r'id="item-(\d+)"', second.text)]
    assert second.status_code == 200
    assert len(second_ids) == 3
    assert set(first_ids).isdisjoint(second_ids)
    assert first_ids + second_ids == sorted(first_ids + second_ids)
    assert 'data-gallery-page="2"' in second.text
    assert 'data-gallery-load-previous' in second.text

    alphabetic = client.get("/fotos", params={**filters, "sort": "name_asc"})
    assert 'data-gallery-date-group=' not in alphabetic.text


def test_gallery_camera_and_location_filters_preserve_state_across_pages(tmp_path: Path):
    client, paths = _client(tmp_path)
    with db.connect(paths.db) as conn:
        for number in range(81):
            conn.execute(
                """INSERT INTO photo_items (filename, path, media_type, creation_date, album, camera, location)
                   VALUES (?, ?, 'photo', '2024-05-01', 'Trip', 'Canon EOS R5', '37.421998,-122.084000')""",
                (f"matching-{number:03}.jpg", str(tmp_path / f"matching-{number:03}.jpg")),
            )
        conn.executemany(
            """INSERT INTO photo_items (filename, path, media_type, creation_date, album, camera, location)
               VALUES (?, ?, 'photo', '2024-05-01', 'Trip', ?, ?)""",
            [
                ("other-camera.jpg", str(tmp_path / "other-camera.jpg"), "Nikon Z8", "37.421998,-122.084000"),
                ("other-location.jpg", str(tmp_path / "other-location.jpg"), "Canon EOS R5", "48.858400,2.294500"),
            ],
        )

    filters = {
        "camera": "Canon EOS R5",
        "location": "37.421998,-122.084000",
        "album": "Trip",
        "date_from": "2024-05-01",
        "date_to": "2024-05-31",
        "sort": "date_desc",
        "layout": "three",
    }
    first = client.get("/fotos", params=filters)
    first_ids = [int(value) for value in re.findall(r'id="item-(\d+)"', first.text)]

    assert first.status_code == 200
    assert len(first_ids) == 80
    assert 'data-gallery-total="81"' in first.text
    assert '<label class="sr-only" for="camera-filter">Câmera</label>' in first.text
    assert '<label class="sr-only" for="location-filter">Localização</label>' in first.text
    assert 'name="camera"' in first.text
    assert 'value="Canon EOS R5" selected' in first.text
    assert 'value="37.421998,-122.084000" selected' in first.text
    next_href = re.search(r'<a[^>]*data-gallery-load-next[^>]*href="([^"]+)"', first.text)
    assert next_href is not None
    next_url = next_href.group(1).replace("&amp;", "&")
    assert parse_qs(urlparse(next_url).query) == {
        **{key: [value] for key, value in filters.items()},
        "page": ["2"],
    }

    second = client.get(next_url)
    second_ids = [int(value) for value in re.findall(r'id="item-(\d+)"', second.text)]
    assert second.status_code == 200
    assert len(second_ids) == 1
    assert set(first_ids).isdisjoint(second_ids)
    assert 'data-gallery-total="81"' in second.text
    assert 'value="Canon EOS R5" selected' in second.text
    assert 'value="37.421998,-122.084000" selected' in second.text
    script = (Path(__file__).resolve().parents[1] / "src" / "localvault" / "static" / "media_viewer.js").read_text(encoding="utf-8")
    assert "new URL(window.location.href)" in script
    assert 'url.searchParams.set("page", String(page))' in script


def test_gallery_hides_metadata_filters_without_nonempty_values(tmp_path: Path):
    client, paths = _client(tmp_path)
    with db.connect(paths.db) as conn:
        conn.execute(
            "INSERT INTO photo_items (filename, path, media_type, camera, location) VALUES (?, ?, 'photo', ?, ?)",
            ("empty-metadata.jpg", str(tmp_path / "empty-metadata.jpg"), "   ", ""),
        )

    response = client.get("/fotos")

    assert response.status_code == 200
    assert 'id="camera-filter"' not in response.text
    assert 'id="location-filter"' not in response.text


def test_gallery_filter_grid_wraps_to_available_width():
    root = Path(__file__).resolve().parents[1]
    styles = (root / "src" / "localvault" / "static" / "styles.css").read_text(encoding="utf-8")

    assert ".media-filters{grid-template-columns:repeat(auto-fit,minmax(min(100%,170px),1fr))}" in styles


def test_gallery_groups_day_month_year_precision_without_changing_dates(tmp_path: Path):
    client, paths = _client(tmp_path)
    values = (
        ("full-date.jpg", "2024:05:23 12:30:00"),
        ("month-only.jpg", "2024-04"),
        ("year-only.jpg", "2023"),
        ("unknown-date.jpg", None),
    )
    with db.connect(paths.db) as conn:
        for filename, date_value in values:
            conn.execute(
                """INSERT INTO photo_items (filename, path, media_type, creation_date)
                   VALUES (?, ?, 'photo', ?)""",
                (filename, str(tmp_path / filename), date_value),
            )
        conn.execute("UPDATE photo_items SET imported_at='' WHERE filename='unknown-date.jpg'")

    response = client.get("/fotos", params={"sort": "date_asc"})

    assert response.status_code == 200
    assert 'data-gallery-date-group="2024-05-23"' in response.text
    assert 'data-gallery-date-precision="day"' in response.text
    assert 'data-gallery-date-group="2024-04"' in response.text
    assert 'data-gallery-date-precision="month"' in response.text
    assert 'data-gallery-date-group="2023"' in response.text
    assert 'data-gallery-date-precision="year"' in response.text
    assert 'data-gallery-date-precision="unknown"' in response.text


def test_gallery_window_and_viewer_keyboard_navigation_are_accessible():
    root = Path(__file__).resolve().parents[1]
    template = (root / "src" / "localvault" / "templates" / "fotos.html").read_text(encoding="utf-8")
    script = (root / "src" / "localvault" / "static" / "media_viewer.js").read_text(encoding="utf-8")

    assert 'data-media-viewer-previous' in template
    assert 'data-media-viewer-next' in template
    assert 'label class="sr-only" for="camera-filter"' in template
    assert 'label class="sr-only" for="location-filter"' in template
    assert 'aria-live="polite"' in template
    assert "IntersectionObserver" in script
    assert "MAX_RENDERED_PAGES = 3" in script
    assert "ArrowLeft" in script
    assert "ArrowRight" in script


def test_gallery_viewer_restores_focus_with_scroll_for_offscreen_targets():
    root = Path(__file__).resolve().parents[1]
    script = (root / "src" / "localvault" / "static" / "media_viewer.js").read_text(encoding="utf-8")
    close_handler = script.split('dialog.addEventListener("close", () => {', 1)[1].split("\n  });", 1)[0]

    assert "opener.focus();" in close_handler
    assert "gallery?.focus();" in close_handler
