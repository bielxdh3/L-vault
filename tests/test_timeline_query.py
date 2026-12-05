from pathlib import Path

from localvault import db
from localvault.config import ensure_directories


def _database(tmp_path: Path):
    paths = ensure_directories(tmp_path / "vault")
    db.init_db(paths.db)
    return paths


def _insert_photo(
    conn, *, filename: str, sha256: str | None, date_value: str, evidence_field: str = "google_metadata_date"
):
    conn.execute(
        """INSERT INTO photo_items
           (filename, path, media_type, google_metadata_date, exif_date, sha256)
           VALUES (?, ?, 'photo', ?, ?, ?)""",
        (
            filename,
            str(Path("synthetic") / filename),
            date_value if evidence_field == "google_metadata_date" else None,
            date_value if evidence_field == "exif_date" else None,
            sha256,
        ),
    )


def test_duplicate_media_hashes_are_grouped_before_pagination_and_keep_source_links(tmp_path: Path):
    from localvault.timeline_query import query_timeline_page

    paths = _database(tmp_path)
    duplicate_hash = "a" * 64
    with db.connect(paths.db) as conn:
        _insert_photo(conn, filename="copy-a.jpg", sha256=duplicate_hash, date_value="2024-01-01")
        _insert_photo(
            conn, filename="copy-b.jpg", sha256=duplicate_hash, date_value="2024-01-03", evidence_field="exif_date"
        )
        _insert_photo(conn, filename="later.jpg", sha256="b" * 64, date_value="2024-01-02")

        first = query_timeline_page(conn, page=1, page_size=1)
        second = query_timeline_page(conn, page=2, page_size=1)

    assert first.total == 2
    assert len(first.items) == 1
    assert first.items[0]["source_identity"] == "1"
    assert first.items[0]["timestamp_field"] == "google_metadata_date"
    assert first.items[0]["timestamp_source"] == "google_metadata"
    assert [item["detail_url"] for item in first.items[0]["duplicate_links"]] == ["/fotos/1", "/fotos/2"]
    assert second.total == 2
    assert [item["source_identity"] for item in second.items] == ["3"]
    assert duplicate_hash not in repr(first.items)
    assert "synthetic/copy-a.jpg" not in repr(first.items)


def test_missing_hashes_keep_distinct_media_and_empty_gmail_source_is_allowed(tmp_path: Path):
    from localvault.timeline_query import query_timeline_page

    paths = _database(tmp_path)
    with db.connect(paths.db) as conn:
        _insert_photo(conn, filename="unhashed-a.jpg", sha256=None, date_value="2024-01-01")
        _insert_photo(conn, filename="unhashed-b.jpg", sha256=None, date_value="2024-01-02")

        result = query_timeline_page(conn, page=1, page_size=10)

    assert result.total == 2
    assert [item["source_identity"] for item in result.items] == ["1", "2"]


def test_large_catalog_page_returns_only_requested_rows_and_uses_sql_limit(tmp_path: Path):
    from localvault.timeline_query import query_timeline_page

    paths = _database(tmp_path)
    with db.connect(paths.db) as conn:
        conn.executemany(
            """INSERT INTO photo_items
               (filename, path, media_type, google_metadata_date, sha256)
               VALUES (?, ?, 'photo', '2024-01-01', ?)""",
            [
                (f"photo-{number:04}.jpg", f"synthetic/photo-{number:04}.jpg", f"{number:064x}")
                for number in range(1000)
            ],
        )
        statements = []
        conn.set_trace_callback(statements.append)
        result = query_timeline_page(conn, page=3, page_size=7)

    assert result.total == 1000
    assert len(result.items) == 7
    assert any("LIMIT 7 OFFSET 14" in statement.upper() for statement in statements)
    assert all(item["source"] == "photos" for item in result.items)


def test_query_works_with_gmail_records_when_photos_are_empty(tmp_path: Path):
    from localvault.timeline_query import query_timeline_page

    paths = _database(tmp_path)
    with db.connect(paths.db) as conn:
        conn.execute(
            """INSERT INTO gmail_messages
               (gmail_id, subject, sender, message_date, raw_sha256)
               VALUES (?, ?, ?, ?, ?)""",
            ("synthetic-message", "Synthetic only", "Only Sender <sender@example.invalid>",
             "Wed, 01 Feb 2023 00:00:00 +0000", "c" * 64),
        )
        result = query_timeline_page(conn, page=1, page_size=5)

    assert result.total == 1
    assert result.items[0]["source"] == "gmail"
    assert result.items[0]["source_identity"] == "synthetic-message"
    assert result.items[0]["timestamp_source"] == "email_date_header"
