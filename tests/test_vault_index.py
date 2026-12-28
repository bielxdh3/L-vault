from pathlib import Path
import os

import pytest

from localvault import db
from localvault.config import ensure_directories
from localvault.vault_index import cleanup_missing_index_entries, dashboard_data, delete_local_file_and_index, open_in_explorer, safe_vault_path


def test_cleanup_missing_index_entries_updates_dashboard_counts(tmp_path: Path):
    root = tmp_path / "vault"
    p = ensure_directories(root)
    db.init_db(p.db)
    message = p.gmail_messages / "old.eml"
    message.parent.mkdir(parents=True, exist_ok=True)
    message.write_bytes(b"email")
    with db.connect(p.db) as conn:
        conn.execute("INSERT INTO gmail_messages (gmail_id,subject,eml_path,raw_sha256,source) VALUES (?,?,?,?,?)", ("1", "Oi", str(message), "hash1", "gmail_api"))
        db.upsert_file(conn, sha256="hash1", path=message, media_type="email", mime_type="message/rfc822", size=5, source="gmail_api")

    assert dashboard_data(p)["stats"]["emails"] == 1
    message.unlink()
    assert dashboard_data(p)["stats"]["emails"] == 0
    assert dashboard_data(p)["stats"]["missing_files"] == 1
    assert cleanup_missing_index_entries(p) >= 1

    with db.connect(p.db) as conn:
        assert conn.execute("SELECT COUNT(*) FROM gmail_messages").fetchone()[0] == 0
        assert conn.execute("SELECT COUNT(*) FROM files").fetchone()[0] == 0


def test_delete_local_file_and_index_removes_file_and_rows(tmp_path: Path):
    root = tmp_path / "vault"
    p = ensure_directories(root)
    db.init_db(p.db)
    photo = p.photos / "2026" / "06" / "photo.jpg"
    photo.parent.mkdir(parents=True, exist_ok=True)
    photo.write_bytes(b"photo")
    with db.connect(p.db) as conn:
        conn.execute("INSERT INTO photo_items (filename,path,media_type,sha256,file_size) VALUES (?,?,?,?,?)", ("photo.jpg", str(photo), "photo", "hash2", 5))
        db.upsert_file(conn, sha256="hash2", path=photo, media_type="photo", mime_type="image/jpeg", size=5, source="photos_takeout")

    delete_local_file_and_index(p, photo)
    assert not photo.exists()
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT COUNT(*) FROM photo_items").fetchone()[0] == 0
        assert conn.execute("SELECT COUNT(*) FROM files").fetchone()[0] == 0


def test_delete_gmail_message_removes_its_body_and_unshared_attachment_files(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    message = p.gmail_messages / "message.eml"
    body_html = p.gmail_messages / "rendered" / "message.html"
    attachment = p.gmail_attachments / "message" / "attachment.txt"
    for path, content in [
        (message, b"email"),
        (body_html, b"<p>body</p>"),
        (attachment, b"attachment"),
    ]:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)

    with db.connect(p.db) as conn:
        message_id = conn.execute(
            "INSERT INTO gmail_messages (gmail_id,subject,eml_path,raw_sha256,source) VALUES (?,?,?,?,?)",
            ("message-1", "Synthetic", str(message), "raw-1", "gmail_api"),
        ).lastrowid
        conn.execute(
            "INSERT INTO gmail_bodies (gmail_message_id,body_text,body_html_path) VALUES (?,?,?)",
            (message_id, "body", str(body_html)),
        )
        conn.execute(
            "INSERT INTO gmail_attachments (gmail_message_id,filename,path) VALUES (?,?,?)",
            (message_id, "attachment.txt", str(attachment)),
        )
        for index, path in enumerate((message, body_html, attachment)):
            conn.execute(
                "INSERT INTO files (sha256,path,size) VALUES (?,?,?)",
                (f"hash-{index}", str(path), path.stat().st_size),
            )

    removed = delete_local_file_and_index(p, message)

    assert removed == 9
    assert not message.exists()
    assert not body_html.exists()
    assert not attachment.exists()
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT COUNT(*) FROM gmail_messages").fetchone()[0] == 0
        assert conn.execute("SELECT COUNT(*) FROM gmail_bodies").fetchone()[0] == 0
        assert conn.execute("SELECT COUNT(*) FROM gmail_attachments").fetchone()[0] == 0
        assert conn.execute("SELECT COUNT(*) FROM files").fetchone()[0] == 0


def test_delete_gmail_message_keeps_body_and_attachment_files_used_by_another_message(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    message = p.gmail_messages / "message-1.eml"
    other_message = p.gmail_messages / "message-2.eml"
    body_html = p.gmail_messages / "rendered" / "shared.html"
    attachment = p.gmail_attachments / "shared" / "attachment.txt"
    for path, content in [
        (message, b"email 1"),
        (other_message, b"email 2"),
        (body_html, b"<p>shared body</p>"),
        (attachment, b"shared attachment"),
    ]:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)

    with db.connect(p.db) as conn:
        first_id = conn.execute(
            "INSERT INTO gmail_messages (gmail_id,subject,eml_path,raw_sha256,source) VALUES (?,?,?,?,?)",
            ("message-1", "First", str(message), "raw-1", "gmail_api"),
        ).lastrowid
        second_id = conn.execute(
            "INSERT INTO gmail_messages (gmail_id,subject,eml_path,raw_sha256,source) VALUES (?,?,?,?,?)",
            ("message-2", "Second", str(other_message), "raw-2", "gmail_api"),
        ).lastrowid
        for message_id, body in ((first_id, "first body"), (second_id, "second body")):
            conn.execute(
                "INSERT INTO gmail_bodies (gmail_message_id,body_text,body_html_path) VALUES (?,?,?)",
                (message_id, body, str(body_html)),
            )
            conn.execute(
                "INSERT INTO gmail_attachments (gmail_message_id,filename,path) VALUES (?,?,?)",
                (message_id, "attachment.txt", str(attachment)),
            )
        for index, path in enumerate((message, other_message, body_html, attachment)):
            conn.execute(
                "INSERT INTO files (sha256,path,size) VALUES (?,?,?)",
                (f"hash-{index}", str(path), path.stat().st_size),
            )

    delete_local_file_and_index(p, message)

    assert not message.exists()
    assert other_message.exists()
    assert body_html.exists()
    assert attachment.exists()
    with db.connect(p.db) as conn:
        assert [row[0] for row in conn.execute("SELECT id FROM gmail_messages")] == [second_id]
        assert [row[0] for row in conn.execute("SELECT gmail_message_id FROM gmail_bodies")] == [second_id]
        assert [row[0] for row in conn.execute("SELECT gmail_message_id FROM gmail_attachments")] == [second_id]
        assert (
            conn.execute(
                "SELECT COUNT(*) FROM files WHERE path IN (?,?)",
                (str(body_html), str(attachment)),
            ).fetchone()[0]
            == 2
        )


def test_delete_refuses_resolved_path_with_different_index_spelling(
    tmp_path: Path, monkeypatch
):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    message = p.gmail_messages / "message.eml"
    body_html = p.gmail_messages / "rendered" / "message.html"
    attachment = p.gmail_attachments / "message" / "attachment.txt"
    for path, content in [
        (message, b"email"),
        (body_html, b"<p>body</p>"),
        (attachment, b"attachment"),
    ]:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)

    with db.connect(p.db) as conn:
        message_id = conn.execute(
            "INSERT INTO gmail_messages (gmail_id,subject,eml_path,raw_sha256,source) VALUES (?,?,?,?,?)",
            ("message-1", "Synthetic", str(message), "raw-1", "gmail_api"),
        ).lastrowid
        conn.execute(
            "INSERT INTO gmail_bodies (gmail_message_id,body_text,body_html_path) VALUES (?,?,?)",
            (message_id, "body", str(body_html)),
        )
        conn.execute(
            "INSERT INTO gmail_attachments (gmail_message_id,filename,path) VALUES (?,?,?)",
            (message_id, "attachment.txt", str(attachment)),
        )
        for index, path in enumerate((message, body_html, attachment)):
            db.upsert_file(
                conn,
                sha256=f"hash-{index}",
                path=path,
                media_type="email",
                mime_type="application/octet-stream",
                size=path.stat().st_size,
                source="gmail_api",
            )

    monkeypatch.chdir(p.root)
    alternate_spelling = Path("vault/gmail/messages/message.eml")

    with pytest.raises(ValueError, match="exact path recorded in the index"):
        delete_local_file_and_index(p, alternate_spelling)

    assert message.exists()
    assert body_html.exists()
    assert attachment.exists()
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT COUNT(*) FROM gmail_messages").fetchone()[0] == 1
        assert conn.execute("SELECT COUNT(*) FROM gmail_bodies").fetchone()[0] == 1
        assert conn.execute("SELECT COUNT(*) FROM gmail_attachments").fetchone()[0] == 1
        assert conn.execute("SELECT COUNT(*) FROM files").fetchone()[0] == 3


def test_delete_gmail_message_keeps_primary_and_reports_related_file_when_second_unlink_fails(
    tmp_path: Path, monkeypatch
):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    message = p.gmail_messages / "message.eml"
    body_html = p.gmail_messages / "rendered" / "message.html"
    attachment = p.gmail_attachments / "message" / "attachment.txt"
    for path, content in [
        (message, b"email"),
        (body_html, b"<p>body</p>"),
        (attachment, b"attachment"),
    ]:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)

    with db.connect(p.db) as conn:
        message_id = conn.execute(
            "INSERT INTO gmail_messages (gmail_id,subject,eml_path,raw_sha256,source) VALUES (?,?,?,?,?)",
            ("message-1", "Synthetic", str(message), "raw-1", "gmail_api"),
        ).lastrowid
        conn.execute(
            "INSERT INTO gmail_bodies (gmail_message_id,body_text,body_html_path) VALUES (?,?,?)",
            (message_id, "body", str(body_html)),
        )
        conn.execute(
            "INSERT INTO gmail_attachments (gmail_message_id,filename,path) VALUES (?,?,?)",
            (message_id, "attachment.txt", str(attachment)),
        )
        for index, path in enumerate((message, body_html, attachment)):
            conn.execute(
                "INSERT INTO files (sha256,path,size) VALUES (?,?,?)",
                (f"hash-{index}", str(path), path.stat().st_size),
            )

    real_unlink = os.unlink
    unlinked: list[Path] = []

    def fail_second_unlink(path, *args, **kwargs):
        unlinked.append(Path(path))
        if len(unlinked) == 2:
            raise PermissionError("synthetic file lock")
        return real_unlink(path, *args, **kwargs)

    monkeypatch.setattr("localvault.vault_index.os.unlink", fail_second_unlink)

    with pytest.raises(OSError) as caught:
        delete_local_file_and_index(p, message)

    succeeded, failed = unlinked
    assert succeeded in {body_html, attachment}
    assert failed in {body_html, attachment}
    assert succeeded != failed
    assert caught.value.remaining_paths == (str(failed),)
    assert str(failed) in str(caught.value)
    assert message.exists()
    assert not succeeded.exists()
    assert failed.exists()
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT COUNT(*) FROM gmail_messages").fetchone()[0] == 1
        body = conn.execute(
            "SELECT body_text,body_html_path FROM gmail_bodies WHERE gmail_message_id=?",
            (message_id,),
        ).fetchone()
        assert body["body_text"] == "body"
        assert body["body_html_path"] == (None if succeeded == body_html else str(body_html))
        assert [row[0] for row in conn.execute("SELECT path FROM gmail_attachments")] == (
            [] if succeeded == attachment else [str(attachment)]
        )
        indexed_paths = {row[0] for row in conn.execute("SELECT path FROM files")}
        assert str(message) in indexed_paths
        assert str(succeeded) not in indexed_paths
        assert str(failed) in indexed_paths


def test_dashboard_recent_files_only_shows_vault_paths(tmp_path: Path):
    root = tmp_path / "vault"
    p = ensure_directories(root)
    db.init_db(p.db)
    photo = p.photos / "2026" / "06" / "photo.jpg"
    photo.parent.mkdir(parents=True, exist_ok=True)
    photo.write_bytes(b"photo")
    outside = p.root / "inbox" / "manual_imports" / "outside.jpg"
    outside.parent.mkdir(parents=True, exist_ok=True)
    outside.write_bytes(b"outside")
    with db.connect(p.db) as conn:
        db.upsert_file(conn, sha256="hash2", path=photo, media_type="photo", mime_type="image/jpeg", size=5, source="photos_takeout")
        db.upsert_file(conn, sha256="hash3", path=outside, media_type="photo", mime_type="image/jpeg", size=7, source="manual_import")

    recent = dashboard_data(p)["recent_files"]

    assert [Path(item["path"]).name for item in recent] == ["photo.jpg"]


def test_dashboard_recent_files_accept_configured_root_symlink_alias(tmp_path: Path):
    actual_root = tmp_path / "actual-vault"
    ensure_directories(actual_root)
    alias_root = tmp_path / "vault-alias"
    try:
        alias_root.symlink_to(actual_root, target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"symlink creation is unavailable: {exc}")

    p = ensure_directories(alias_root)
    db.init_db(p.db)
    photo = p.photos / "synthetic.jpg"
    photo.write_bytes(b"synthetic")
    with db.connect(p.db) as conn:
        db.upsert_file(conn, sha256="alias", path=photo, media_type="photo", mime_type="image/jpeg", size=9, source="photos_takeout")

    recent = dashboard_data(p)["recent_files"]

    assert [Path(item["path"]).name for item in recent] == ["synthetic.jpg"]


def test_dashboard_ignores_indexed_files_outside_vault(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    outside = p.config / "synthetic.txt"
    outside.write_text("synthetic", encoding="utf-8")
    with db.connect(p.db) as conn:
        db.upsert_file(conn, sha256="outside", path=outside, media_type="file", mime_type="text/plain", size=9, source="synthetic")

    stats = dashboard_data(p)["stats"]

    assert stats["storage"] == 0
    assert stats["missing_files"] == 0


def test_cleanup_removes_index_entries_outside_vault_without_deleting_files(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    outside = p.config / "synthetic.txt"
    outside.write_text("synthetic", encoding="utf-8")
    with db.connect(p.db) as conn:
        db.upsert_file(conn, sha256="outside", path=outside, media_type="file", mime_type="text/plain", size=9, source="synthetic")

    removed = cleanup_missing_index_entries(p)

    assert removed == 0
    assert outside.read_text(encoding="utf-8") == "synthetic"
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT COUNT(*) FROM files").fetchone()[0] == 1


def test_cleanup_ignores_catalog_entry_outside_localvault_root(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    external = tmp_path / "synthetic-external.txt"
    external.write_text("synthetic", encoding="utf-8")
    with db.connect(p.db) as conn:
        db.upsert_file(conn, sha256="external", path=external, media_type="file", mime_type="text/plain", size=9, source="synthetic")

    assert cleanup_missing_index_entries(p) == 0
    assert external.read_text(encoding="utf-8") == "synthetic"
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT COUNT(*) FROM files").fetchone()[0] == 1


def test_dashboard_stats_include_managed_takeout_inbox_files(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    archive = p.google_takeout_inbox / "synthetic-takeout.zip"
    archive.write_bytes(b"synthetic")
    with db.connect(p.db) as conn:
        db.upsert_file(conn, sha256="synthetic", path=archive, media_type="file", mime_type="application/zip", size=9, source="source_sync_google_takeout")

    stats = dashboard_data(p)["stats"]
    assert stats["storage"] == 9
    assert stats["missing_files"] == 0

    archive.unlink()
    assert dashboard_data(p)["stats"]["missing_files"] == 1
    assert cleanup_missing_index_entries(p) == 1


def test_delete_rejects_paths_outside_vault_without_deleting_files(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    outside = p.config / "synthetic.txt"
    outside.write_text("synthetic", encoding="utf-8")

    with pytest.raises(ValueError):
        delete_local_file_and_index(p, outside)

    assert outside.read_text(encoding="utf-8") == "synthetic"


def test_delete_rechecks_vault_containment_at_filesystem_boundary(monkeypatch, tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    outside = p.config / "synthetic.txt"
    outside.write_text("synthetic", encoding="utf-8")
    monkeypatch.setattr("localvault.vault_index.safe_vault_path", lambda *_args, **_kwargs: outside)

    with pytest.raises(ValueError):
        delete_local_file_and_index(p, outside)

    assert outside.read_text(encoding="utf-8") == "synthetic"


def test_delete_uses_abspath_value_checked_at_filesystem_boundary(monkeypatch, tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    db.init_db(p.db)
    target = p.photos / "synthetic.txt"
    target.write_text("synthetic", encoding="utf-8")
    nested = target.parent / "nested"
    nested.mkdir()
    noncanonical = nested / ".." / target.name
    with db.connect(p.db) as conn:
        conn.execute(
            "INSERT INTO files (sha256,path,size) VALUES (?,?,?)",
            ("synthetic", os.fspath(noncanonical), target.stat().st_size),
        )
    monkeypatch.setattr("localvault.vault_index.safe_vault_path", lambda *_args, **_kwargs: noncanonical)
    monkeypatch.setattr("localvault.vault_index.os.path.realpath", lambda value: os.fspath(value))
    original_unlink = os.unlink
    unlinked = []

    def record_unlink(path, *args, **kwargs):
        unlinked.append(os.fspath(path))
        return original_unlink(path, *args, **kwargs)

    monkeypatch.setattr("localvault.vault_index.os.unlink", record_unlink)

    delete_local_file_and_index(p, noncanonical)

    assert unlinked == [os.path.abspath(os.fspath(noncanonical))]
    assert not target.exists()


def test_safe_vault_path_can_require_storage_folder(tmp_path: Path):
    root = tmp_path / "vault"
    p = ensure_directories(root)
    target = p.photos / "photo.jpg"
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(b"photo")
    assert safe_vault_path(p.root, str(target), require_vault=True) == target.resolve()
    try:
        safe_vault_path(p.root, str(p.inbox / "photo.jpg"), require_vault=True)
    except ValueError:
        pass
    else:
        raise AssertionError("expected inbox path to be blocked")


def test_safe_vault_path_preserves_case_sensitive_path_spelling(monkeypatch, tmp_path: Path):
    p = ensure_directories(tmp_path / "Vault")
    target = p.photos / "MixedCase.JPG"
    target.write_bytes(b"photo")
    monkeypatch.setattr(os.path, "normcase", lambda path: os.fspath(path).lower())
    monkeypatch.setattr(os.path, "realpath", lambda path: os.fspath(path))

    resolved = safe_vault_path(p.root, str(target), require_vault=True)

    assert os.fspath(resolved) == os.fspath(target)


def test_safe_vault_path_rejects_symlink_escape(tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    outside = tmp_path / "outside"
    outside.mkdir()
    link = p.photos / "outside-link"
    try:
        link.symlink_to(outside, target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"symlink creation is unavailable: {exc}")

    with pytest.raises(ValueError):
        safe_vault_path(p.root, str(link / "synthetic.txt"), require_vault=True)


def test_open_in_explorer_quotes_selected_file(monkeypatch, tmp_path: Path):
    if os.name != "nt":
        return
    p = ensure_directories(tmp_path / "vault")
    target = p.photos / "folder with spaces" / "file with spaces.mp4"
    target.parent.mkdir()
    target.write_bytes(b"video")
    calls = []

    monkeypatch.setattr("localvault.vault_index.subprocess.Popen", lambda command: calls.append(command))

    open_in_explorer(p.root, target)

    assert calls == [["explorer.exe", f"/select,{target}"]]


def test_open_in_explorer_uses_abspath_value_checked_at_filesystem_boundary(monkeypatch, tmp_path: Path):
    if os.name != "nt":
        pytest.skip("Explorer is only available on Windows")
    p = ensure_directories(tmp_path / "vault")
    target = p.photos / "synthetic.mp4"
    target.write_bytes(b"video")
    nested = target.parent / "nested"
    nested.mkdir()
    noncanonical = nested / ".." / target.name
    monkeypatch.setattr("localvault.vault_index.safe_vault_path", lambda *_args, **_kwargs: noncanonical)
    monkeypatch.setattr("localvault.vault_index.os.path.realpath", lambda value: os.fspath(value))
    calls = []
    monkeypatch.setattr("localvault.vault_index.subprocess.Popen", lambda command: calls.append(command))

    open_in_explorer(p.root, noncanonical)

    expected = os.path.abspath(os.fspath(noncanonical))
    assert calls == [["explorer.exe", f"/select,{expected}"]]


def test_open_in_explorer_rejects_path_outside_vault(tmp_path: Path):
    if os.name != "nt":
        return
    p = ensure_directories(tmp_path / "vault")
    outside = p.config / "synthetic.txt"
    outside.write_text("synthetic", encoding="utf-8")

    with pytest.raises(ValueError):
        open_in_explorer(p.root, outside)

    assert outside.read_text(encoding="utf-8") == "synthetic"


def test_open_in_explorer_rechecks_vault_containment_before_filesystem_access(monkeypatch, tmp_path: Path):
    p = ensure_directories(tmp_path / "vault")
    outside = p.config / "synthetic.txt"
    outside.write_text("synthetic", encoding="utf-8")
    monkeypatch.setattr("localvault.vault_index.safe_vault_path", lambda *_args, **_kwargs: outside)

    with pytest.raises(ValueError):
        open_in_explorer(p.root, outside)

    assert outside.read_text(encoding="utf-8") == "synthetic"
