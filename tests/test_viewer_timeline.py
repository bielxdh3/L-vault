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
