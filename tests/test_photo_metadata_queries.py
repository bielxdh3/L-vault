from pathlib import Path

import sqlite3

import pytest

from localvault import db
from localvault.config import ensure_directories
from localvault.photo_metadata import photo_filter_clauses, photo_filter_options, query_photo_page


def test_camera_and_location_filters_return_only_matching_catalog_rows(tmp_path: Path):
    paths = ensure_directories(tmp_path / "vault")
    db.init_db(paths.db)
    with db.connect(paths.db) as conn:
        conn.executemany(
            """INSERT INTO photo_items (filename, path, camera, location) VALUES (?, ?, ?, ?)""",
            [
                ("a.jpg", "private/a.jpg", "Canon EOS R5", "37.421998,-122.084000"),
                ("b.jpg", "private/b.jpg", "Canon EOS R5", "48.858400,2.294500"),
                ("c.jpg", "private/c.jpg", "Nikon Z8", None),
            ],
        )

        options = photo_filter_options(conn)
        camera_page = query_photo_page(conn, camera="Canon EOS R5", page_size=1)
        location_page = query_photo_page(conn, location="37.421998,-122.084000")
        injected = query_photo_page(conn, camera="Canon' OR 1=1 --")

    assert options.cameras == ("Canon EOS R5", "Nikon Z8")
    assert options.locations == ("37.421998,-122.084000", "48.858400,2.294500")
    assert options.camera_available
    assert options.location_available
    assert camera_page.total == 2
    assert len(camera_page.items) == 1
    assert camera_page.items[0]["filename"] == "a.jpg"
    assert location_page.total == 1
    assert location_page.items[0]["filename"] == "a.jpg"
    assert injected.total == 0
    assert "path" not in camera_page.items[0]
    assert "sha256" not in camera_page.items[0]


def test_metadata_filter_page_validates_bounds_and_uses_stable_order(tmp_path: Path):
    paths = ensure_directories(tmp_path / "vault")
    db.init_db(paths.db)
    with db.connect(paths.db) as conn:
        conn.executemany(
            "INSERT INTO photo_items (filename, path) VALUES (?, ?)",
            [("b.jpg", "private/b.jpg"), ("a.jpg", "private/a.jpg")],
        )
        page = query_photo_page(conn, page=1, page_size=1)
        options = photo_filter_options(conn)

        with pytest.raises(ValueError, match="page must be a positive integer"):
            query_photo_page(conn, page=0)

    assert page.total == 2
    assert len(page.items) == 1
    assert page.items[0]["filename"] == "b.jpg"
    assert options.cameras == ()
    assert options.locations == ()
    assert not options.camera_available
    assert not options.location_available


def test_metadata_filter_helpers_handle_catalogs_without_metadata_columns():
    connection = sqlite3.connect(":memory:")
    connection.row_factory = sqlite3.Row
    connection.execute("CREATE TABLE photo_items (id INTEGER PRIMARY KEY, filename TEXT)")

    options = photo_filter_options(connection)
    assert not options.camera_available
    assert not options.location_available
    with pytest.raises(ValueError, match="camera filter is unavailable"):
        photo_filter_clauses(connection, camera="Canon EOS R5")
    with pytest.raises(ValueError, match="location filter is unavailable"):
        query_photo_page(connection, location="37.421998,-122.084000")


def test_metadata_options_are_hidden_when_columns_have_only_blank_values(tmp_path: Path):
    paths = ensure_directories(tmp_path / "vault")
    db.init_db(paths.db)
    with db.connect(paths.db) as conn:
        conn.execute(
            "INSERT INTO photo_items (filename, path, camera, location) VALUES (?, ?, ?, ?)",
            ("empty.jpg", "private/empty.jpg", "   ", ""),
        )
        options = photo_filter_options(conn)

    assert options.cameras == ()
    assert options.locations == ()
    assert not options.camera_available
    assert not options.location_available
