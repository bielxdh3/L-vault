from pathlib import Path

from fastapi.testclient import TestClient

from localvault import db
from localvault.auth import set_password
from localvault.config import ensure_directories
from localvault.viewer import create_app


def _client(tmp_path: Path) -> tuple[TestClient, object]:
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    set_password(p.root, "synthetic-password")
    client = TestClient(create_app(p.root))
    return client, p


def test_timeline_is_authenticated_and_renders_paged_items_with_timestamp_provenance(tmp_path: Path):
    client, p = _client(tmp_path)
    assert client.get("/timeline", follow_redirects=False).status_code == 303
    assert client.post("/login", data={"password": "synthetic-password"}, follow_redirects=False).status_code == 303

    with db.connect(p.db) as conn:
        conn.execute(
            """INSERT INTO gmail_messages
               (gmail_id, subject, message_date, eml_path, raw_sha256, source)
               VALUES (?, ?, ?, ?, ?, ?)""",
            ("synthetic-gmail-id", "<Synthetic message>", "Wed, 01 Feb 2023 00:00:00 +0000",
             str(tmp_path / "private" / "mail.eml"), "synthetic-mail-hash", "gmail_api"),
        )
        for number in range(20):
            day = number + 2
            if number == 0:
                creation_date = "2023:01:01 12:00:00"
                google_metadata_date = None
                exif_date = None
            elif number == 1:
                creation_date = None
                google_metadata_date = None
                exif_date = "2023:01:02 12:00:00"
            else:
                creation_date = f"2023-02-{day:02}T12:00:00+00:00"
                google_metadata_date = creation_date
                exif_date = f"2023-01-{day:02}T12:00:00+00:00"
            conn.execute(
                """INSERT INTO photo_items
                   (filename, path, media_type, creation_date, google_metadata_date, exif_date)
                   VALUES (?, ?, ?, ?, ?, ?)""",
                (f"photo-{number:02}.jpg", str(tmp_path / "private" / f"photo-{number:02}.jpg"), "photo",
                 creation_date, google_metadata_date, exif_date),
            )

    first = client.get("/timeline")
    assert first.status_code == 200
    assert '<a href="/timeline"' in first.text
    assert ">Linha do tempo</a>" in first.text
    assert "Itens 1-20 de 21" in first.text
    assert "&lt;Synthetic message&gt;" in first.text
    assert "message_date" in first.text
    assert "email_date_header" in first.text
    assert "2023-02-01T00:00:00+00:00" in first.text
    assert "google_metadata_date" in first.text
    assert "google_metadata" in first.text
    assert "high" in first.text
    assert "2023-01-01" in first.text
    assert "2023-01-02" in first.text
    assert "creation_date" in first.text
    assert "exif_date" in first.text
    assert "exif" in first.text
    assert "photo_index" not in first.text
    assert "Confiança" in first.text
    assert "Precisão" in first.text
    assert 'href="/gmail/1"' in first.text
    assert 'href="/fotos/1"' in first.text
    assert 'href="/timeline?page=2"' in first.text
    assert str(tmp_path / "private") not in first.text

    last = client.get("/timeline?page=2")
    assert last.status_code == 200
    assert "Itens 21-21 de 21" in last.text
    assert "photo-19.jpg" in last.text
    assert 'href="/timeline?page=1"' in last.text
    assert 'href="/timeline?page=3"' not in last.text

    beyond_last_page = client.get("/timeline?page=999", follow_redirects=False)
    assert beyond_last_page.status_code == 303
    assert beyond_last_page.headers["location"] == "/timeline?page=2"


def test_timeline_filters_email_dates_with_attached_numeric_offsets(tmp_path: Path):
    client, p = _client(tmp_path)
    client.post("/login", data={"password": "synthetic-password"}, follow_redirects=False)

    with db.connect(p.db) as conn:
        conn.executemany(
            """INSERT INTO gmail_messages
               (gmail_id, subject, message_date, eml_path, raw_sha256, source)
               VALUES (?, ?, ?, ?, ?, ?)""",
            [
                ("negative-offset", "Negative offset", "Fri, 21 Nov 1997 09:55:06-0600",
                 str(tmp_path / "private" / "negative.eml"), "synthetic-negative", "gmail_api"),
                ("positive-offset", "Positive offset", "Fri, 21 Nov 1997 09:55:06+0530",
                 str(tmp_path / "private" / "positive.eml"), "synthetic-positive", "gmail_api"),
            ],
        )

    response = client.get("/timeline?date_from=1997-11-21&date_to=1997-11-21")

    assert response.status_code == 200
    assert "Itens 1-2 de 2" in response.text
    assert "Negative offset" in response.text
    assert "Positive offset" in response.text
    assert "1997-11-21T09:55:06-06:00" in response.text
    assert "1997-11-21T09:55:06+05:30" in response.text


def test_timeline_filters_sources_media_dates_and_preserves_filters_across_pages(tmp_path: Path):
    client, p = _client(tmp_path)
    client.post("/login", data={"password": "synthetic-password"}, follow_redirects=False)

    with db.connect(p.db) as conn:
        for number in range(22):
            day = number + 1
            conn.execute(
                """INSERT INTO photo_items
                   (filename, path, media_type, google_metadata_date)
                   VALUES (?, ?, ?, ?)""",
                (f"filtered-{number:02}.jpg", str(tmp_path / f"filtered-{number:02}.jpg"), "photo",
                 f"2023-02-{day:02}T12:00:00+00:00"),
            )

    first = client.get(
        "/timeline?source=photos&media_type=photo&date_from=2023-02-01&date_to=2023-02-22"
    )

    assert first.status_code == 200
    assert "Itens 1-20 de 22" in first.text
    assert "filtered-00.jpg" in first.text
    assert "filtered-20.jpg" not in first.text
    assert 'href="/timeline?page=2&amp;source=photos&amp;media_type=photo&amp;date_from=2023-02-01&amp;date_to=2023-02-22"' in first.text
    assert '<label for="timeline-source">Fonte</label>' in first.text
    assert "2023-02-01" in first.text

    last = client.get(
        "/timeline?page=2&source=photos&media_type=photo&date_from=2023-02-01&date_to=2023-02-22"
    )
    assert "Itens 21-22 de 22" in last.text
    assert "filtered-20.jpg" in last.text
    assert "filtered-21.jpg" in last.text
    assert "filtered-00.jpg" not in last.text


def test_timeline_person_filter_matches_email_address_without_exposing_archive_paths(tmp_path: Path):
    client, p = _client(tmp_path)
    client.post("/login", data={"password": "synthetic-password"}, follow_redirects=False)

    with db.connect(p.db) as conn:
        conn.execute(
            """INSERT INTO gmail_messages
               (gmail_id, subject, sender, recipients, message_date, eml_path, raw_sha256, source)
               VALUES (?, ?, ?, ?, ?, ?, ?, ?)""",
            ("alice-message", "Alice note", "Alice Example <alice@example.invalid>", "Bob <bob@example.invalid>",
             "Wed, 01 Feb 2023 00:00:00 +0000", str(tmp_path / "private" / "alice.eml"),
             "alice-message-hash", "gmail_takeout"),
        )
        conn.execute(
            """INSERT INTO gmail_messages
               (gmail_id, subject, sender, recipients, message_date, eml_path, raw_sha256, source)
               VALUES (?, ?, ?, ?, ?, ?, ?, ?)""",
            ("quoted-local-message", "Quoted local note",
             'Alice <"first  last"@example.invalid>', '"bare local"@example.invalid',
             "Thu, 02 Feb 2023 03:00:00 +0000", str(tmp_path / "private" / "quoted-local.eml"),
             "quoted-local-message-hash", "gmail_takeout"),
        )
        conn.execute(
            """INSERT INTO gmail_messages
               (gmail_id, subject, sender, message_date, eml_path, raw_sha256, source)
               VALUES (?, ?, ?, ?, ?, ?, ?)""",
            ("bob-message", "Bob note", "Bob <bob@example.invalid>", "Thu, 02 Feb 2023 00:00:00 +0000",
             str(tmp_path / "private" / "bob.eml"), "bob-message-hash", "gmail_takeout"),
        )

    response = client.get("/timeline?source=gmail&person=ALICE%40EXAMPLE.INVALID")

    assert response.status_code == 200
    assert "Alice note" in response.text
    assert "Bob note" not in response.text
    assert "alice@example.invalid" in response.text
    assert str(tmp_path / "private") not in response.text
    assert "Nenhum evento disponível" not in response.text

    for address in ('"first  last"@example.invalid', '"bare local"@example.invalid'):
        exact = client.get("/timeline", params={"source": "gmail", "person": address})
        assert exact.status_code == 200
        assert "Quoted local note" in exact.text
        assert "Alice note" not in exact.text
        assert "Bob note" not in exact.text

    collapsed_local_part = client.get(
        "/timeline",
        params={"source": "gmail", "person": '"first last"@example.invalid'},
    )
    assert collapsed_local_part.status_code == 200
    assert "Quoted local note" not in collapsed_local_part.text


def test_timeline_person_filter_discards_comments_and_address_whitespace(tmp_path: Path):
    client, p = _client(tmp_path)
    client.post("/login", data={"password": "synthetic-password"}, follow_redirects=False)

    with db.connect(p.db) as conn:
        conn.execute(
            """INSERT INTO gmail_messages (gmail_id, subject, sender)
               VALUES (?, ?, ?)""",
            ("commented-email", "Commented address note", "Alice <alice (nota) @example.invalid>"),
        )

    response = client.get(
        "/timeline",
        params={"source": "gmail", "person": "alice@example.invalid"},
    )

    assert response.status_code == 200
    assert "Commented address note" in response.text


def test_timeline_person_filter_matches_original_and_collapsed_display_name_whitespace(tmp_path: Path):
    client, p = _client(tmp_path)
    client.post("/login", data={"password": "synthetic-password"}, follow_redirects=False)

    with db.connect(p.db) as conn:
        conn.executemany(
            """INSERT INTO gmail_messages (gmail_id, subject, sender)
               VALUES (?, ?, ?)""",
            [
                ("display-name-whitespace", "Collapsed display name", '"Alice  Smith" <alice@example.invalid>'),
                ("display-name-tab", "Tab display name", '"Bob\t Smith" <bob@example.invalid>'),
            ],
        )

    for person, title in [
        ("Alice  Smith", "Collapsed display name"),
        ("alice  smith", "Collapsed display name"),
        ("Alice Smith", "Collapsed display name"),
        ("Bob\t Smith", "Tab display name"),
        ("Bob Smith", "Tab display name"),
    ]:
        response = client.get(
            "/timeline",
            params={"source": "gmail", "person": person},
        )

        assert response.status_code == 200
        assert title in response.text


def test_timeline_rejects_reversed_date_range(tmp_path: Path):
    client, _ = _client(tmp_path)
    client.post("/login", data={"password": "synthetic-password"}, follow_redirects=False)

    response = client.get("/timeline?date_from=2023-02-03&date_to=2023-02-02")

    assert response.status_code == 422


def test_timeline_location_filter_is_available_only_when_catalog_has_location_metadata(tmp_path: Path):
    client, p = _client(tmp_path)
    assert client.get("/timeline?location=Rome", follow_redirects=False).status_code == 303
    client.post("/login", data={"password": "synthetic-password"}, follow_redirects=False)

    default_view = client.get("/timeline")
    assert default_view.status_code == 200
    assert 'name="location"' not in default_view.text

    unsupported = client.get("/timeline?location=Rome")
    assert unsupported.status_code == 422

    with db.connect(p.db) as conn:
        conn.execute(
            """INSERT INTO photo_items
               (filename, path, media_type, google_metadata_date, location)
               VALUES (?, ?, 'photo', ?, ?)""",
            ("rome.jpg", str(tmp_path / "private" / "rome.jpg"), "2024-01-01", "Rome"),
        )
        conn.execute(
            """INSERT INTO photo_items
               (filename, path, media_type, google_metadata_date, location)
               VALUES (?, ?, 'photo', ?, ?)""",
            ("paris.jpg", str(tmp_path / "private" / "paris.jpg"), "2024-01-02", "Paris"),
        )

    response = client.get("/timeline?location=Rome")

    assert response.status_code == 200
    assert '<label for="timeline-location">Localização</label>' in response.text
    assert "rome.jpg" in response.text
    assert "paris.jpg" not in response.text
    assert str(tmp_path / "private") not in response.text
