import base64
import hashlib
import json
from email.message import EmailMessage
from pathlib import Path

import pytest
import yaml

from localvault import db
from localvault.cli import prepare, run_with_report
from localvault.gmail_api import backup_gmail_api
from localvault.gmail_takeout import ingest_gmail_takeout
from localvault.photos import ingest_photos_takeout
from localvault.reports import RunReport, finish_run, start_run
from localvault.vault_index import cleanup_missing_index_entries, delete_local_file_and_index


def _finish_photo_import(p, *, status="ok", fail_after_import=False):
    report = start_run(p.db, RunReport(source="photos_takeout", mode="takeout"))
    ingest_photos_takeout(p, report)
    if fail_after_import:
        report.error("synthetic-failure.jpg", "synthetic fixture failure")
    finish_run(p.db, p.reports, report, status=status)
    return report


def _manifest(p, run_id):
    with db.connect(p.db) as conn:
        table = conn.execute(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='import_manifests'"
        ).fetchone()
        assert table is not None, "import manifest storage is missing"
        row = conn.execute(
            "SELECT payload,sha256 FROM import_manifests WHERE run_id=?", (run_id,)
        ).fetchone()
    assert row is not None, f"import manifest missing for run {run_id}"
    return json.loads(row["payload"]), row["payload"], row["sha256"]


def test_manifest_membership_is_per_operation_and_omits_duplicates_and_skips(tmp_path: Path):
    p = prepare(tmp_path / "vault")
    source = p.google_takeout_inbox / "synthetic"
    source.mkdir()
    first_file = source / "first.jpg"
    first_file.write_bytes(b"first synthetic photo")
    (source / "ignored.txt").write_bytes(b"not an importable object")

    first = _finish_photo_import(p)
    first_manifest, first_payload, first_digest = _manifest(p, first.run_id)

    second_file = source / "second.jpg"
    second_file.write_bytes(b"second synthetic photo")
    second = _finish_photo_import(p)
    second_manifest, second_payload, second_digest = _manifest(p, second.run_id)
    second_report_payload = json.loads(Path(second.report_path).read_text(encoding="utf-8"))

    duplicate_only = _finish_photo_import(p)
    duplicate_manifest, _, _ = _manifest(p, duplicate_only.run_id)

    first_object, = first_manifest["objects"]
    second_object, = second_manifest["objects"]
    assert first_object == {
        "id": first_object["id"],
        "logical_path": f"objects/{first_object['id']}",
        "size": len(b"first synthetic photo"),
        "sha256": hashlib.sha256(b"first synthetic photo").hexdigest(),
        "source_type": "photos_takeout",
    }
    assert second_object == {
        "id": second_object["id"],
        "logical_path": f"objects/{second_object['id']}",
        "size": len(b"second synthetic photo"),
        "sha256": hashlib.sha256(b"second synthetic photo").hexdigest(),
        "source_type": "photos_takeout",
    }
    assert first_object["id"] != second_object["id"]
    assert [item["id"] for item in first_manifest["objects"]] == [first_object["id"]]
    assert [item["id"] for item in second_manifest["objects"]] == [second_object["id"]]
    assert duplicate_manifest["objects"] == []
    assert first_manifest["counts"]["skipped_duplicates"] == 0
    assert second_manifest["counts"]["skipped_duplicates"] == 1
    assert duplicate_manifest["counts"]["skipped_duplicates"] == 2
    assert all("ignored" not in item["logical_path"] for item in first_manifest["objects"] + second_manifest["objects"])

    assert first_manifest["status"] == second_manifest["status"] == duplicate_manifest["status"] == "completed"
    assert first_manifest["operation_id"] == first.run_id
    assert second_manifest["operation_id"] == second.run_id
    assert duplicate_manifest["operation_id"] == duplicate_only.run_id
    assert first_manifest["source"] == second_manifest["source"] == "photos_takeout"
    assert first_manifest["mode"] == second_manifest["mode"] == "takeout"
    assert json.dumps(first_manifest, ensure_ascii=True, sort_keys=True, separators=(",", ":")) == first_payload
    assert json.dumps(second_manifest, ensure_ascii=True, sort_keys=True, separators=(",", ":")) == second_payload
    assert first_digest == hashlib.sha256(first_payload.encode("utf-8")).hexdigest()
    assert second_digest == hashlib.sha256(second_payload.encode("utf-8")).hexdigest()
    assert str(p.root) not in first_payload + second_payload
    assert first.import_manifest_evidence["sha256"] == first_digest
    assert second.import_manifest_evidence["sha256"] == second_digest
    assert second_report_payload["import_manifest_evidence"] == second.import_manifest_evidence

    from localvault.import_manifest import build_import_manifest

    with db.connect(p.db) as conn:
        assert build_import_manifest(conn, first.run_id) == (first_payload, first_digest)
        assert build_import_manifest(conn, second.run_id) == (second_payload, second_digest)


@pytest.mark.parametrize(("run_status", "report_status"), [("warning", "warning"), ("failed", "failed")])
def test_partial_or_failed_import_manifest_is_never_complete(tmp_path: Path, run_status, report_status):
    p = prepare(tmp_path / run_status)
    source = p.google_takeout_inbox / "synthetic"
    source.mkdir()
    (source / "captured.jpg").write_bytes(b"captured before failure")

    report = _finish_photo_import(p, status=report_status, fail_after_import=True)
    manifest, _, _ = _manifest(p, report.run_id)

    assert report.status == run_status
    assert manifest["status"] == "incomplete"
    assert manifest["run_status"] == run_status
    assert manifest["counts"]["captured_objects"] == 1
    assert manifest["counts"]["failed_items"] == 1
    assert len(manifest["objects"]) == 1


def test_gmail_message_and_attachment_share_the_import_operation(tmp_path: Path):
    p = prepare(tmp_path / "vault")
    source = p.google_takeout_inbox / "synthetic"
    source.mkdir()
    (source / "mail.mbox").write_text(_mbox_message_with_attachment(), encoding="utf-8", newline="\n")
    report = start_run(p.db, RunReport(source="gmail", mode="takeout"))

    ingest_gmail_takeout(p, report)
    finish_run(p.db, p.reports, report)
    manifest, _, _ = _manifest(p, report.run_id)

    duplicate = start_run(p.db, RunReport(source="gmail", mode="takeout"))
    ingest_gmail_takeout(p, duplicate)
    finish_run(p.db, p.reports, duplicate)
    duplicate_manifest, _, _ = _manifest(p, duplicate.run_id)

    assert report.status == "ok"
    assert manifest["status"] == "completed"
    assert manifest["counts"]["captured_objects"] == 2
    assert {item["source_type"] for item in manifest["objects"]} == {
        "gmail_takeout", "gmail_takeout_attachment",
    }
    serialized = json.dumps(manifest)
    assert "fixture.bin" not in serialized
    assert "Synthetic import fixture" not in serialized
    assert duplicate_manifest["status"] == "completed"
    assert duplicate_manifest["objects"] == []
    assert duplicate_manifest["counts"]["skipped_duplicates"] == 1


def test_gmail_api_cli_run_links_message_and_attachment_to_its_manifest(monkeypatch, tmp_path: Path):
    p = prepare(tmp_path / "vault")
    (p.config / "config.yaml").write_text(yaml.safe_dump({
        "gmail": {
            "api_enabled": True,
            "credentials_file": str(p.config / "credentials.json"),
            "token_file": str(p.config / "token.json"),
        }
    }), encoding="utf-8")
    message = EmailMessage()
    message["Message-ID"] = "<manifest-api@example.invalid>"
    message["Subject"] = "Synthetic API import"
    message["From"] = "Sender <sender@example.invalid>"
    message["To"] = "Receiver <receiver@example.invalid>"
    message.set_content("Synthetic API message")
    message.add_attachment(b"synthetic API attachment", maintype="application", subtype="octet-stream",
                           filename="private-name.bin")
    response = {
        "raw": base64.urlsafe_b64encode(message.as_bytes()).decode("ascii"),
        "internalDate": "1700000000000",
        "threadId": "thread-1",
        "labelIds": ["INBOX"],
        "snippet": "Synthetic snippet",
    }

    class Request:
        def __init__(self, body):
            self.body = body

        def execute(self):
            return self.body

    class Messages:
        def list(self, **kwargs):
            assert kwargs["userId"] == "me"
            return Request({"messages": [{"id": "manifest-api"}]})

        def get(self, **kwargs):
            assert kwargs == {"userId": "me", "id": "manifest-api", "format": "raw"}
            return Request(response)

    class Users:
        def messages(self):
            return Messages()

    class Service:
        def users(self):
            return Users()

    monkeypatch.setattr("localvault.gmail_api._service", lambda credentials, token: Service())

    report = run_with_report(p.root, "gmail", "api", backup_gmail_api)
    manifest, payload, digest = _manifest(p, report.run_id)

    assert report.status == "ok"
    assert manifest["operation_id"] == report.run_id
    assert manifest["status"] == "completed"
    assert {obj["source_type"] for obj in manifest["objects"]} == {
        "gmail_api", "gmail_api_attachment",
    }
    assert manifest["counts"]["captured_objects"] == 2
    assert "private-name.bin" not in payload
    assert "Synthetic API message" not in payload
    assert hashlib.sha256(payload.encode("utf-8")).hexdigest() == digest
    assert report.import_manifest_evidence["sha256"] == digest


@pytest.mark.parametrize("cleanup_missing", [False, True], ids=["normal-delete", "missing-file-cleanup"])
def test_sealed_manifest_survives_catalog_file_deletion(tmp_path: Path, cleanup_missing: bool):
    p = prepare(tmp_path / "vault")
    source = p.google_takeout_inbox / "synthetic"
    source.mkdir()
    (source / "preserved.jpg").write_bytes(b"synthetic photo bytes")

    report = _finish_photo_import(p)
    manifest, payload, digest = _manifest(p, report.run_id)
    object_id = manifest["objects"][0]["id"]
    manifest_bytes = payload.encode("utf-8")
    assert hashlib.sha256(manifest_bytes).hexdigest() == digest

    with db.connect(p.db) as conn:
        assert conn.execute("PRAGMA foreign_keys").fetchone()[0] == 1
        indexed_path = Path(conn.execute("SELECT path FROM files WHERE id=?", (object_id,)).fetchone()[0])

    if cleanup_missing:
        indexed_path.unlink()
        assert cleanup_missing_index_entries(p) >= 2
    else:
        assert delete_local_file_and_index(p, indexed_path) >= 3

    assert not indexed_path.exists()
    with db.connect(p.db) as conn:
        assert conn.execute("SELECT COUNT(*) FROM files WHERE id=?", (object_id,)).fetchone()[0] == 0
        assert conn.execute("SELECT COUNT(*) FROM photo_items WHERE path=?", (str(indexed_path),)).fetchone()[0] == 0
        assert conn.execute("SELECT COUNT(*) FROM import_run_objects WHERE run_id=? AND file_id=?",
                            (report.run_id, object_id)).fetchone()[0] == 1
        saved = conn.execute("SELECT payload,sha256 FROM import_manifests WHERE run_id=?",
                             (report.run_id,)).fetchone()
        assert saved["payload"].encode("utf-8") == manifest_bytes
        assert saved["sha256"] == digest
        assert hashlib.sha256(saved["payload"].encode("utf-8")).hexdigest() == saved["sha256"]


def test_new_database_does_not_link_import_history_to_live_files(tmp_path: Path):
    database = tmp_path / "new.sqlite"
    db.init_db(database)

    with db.connect(database) as conn:
        assert conn.execute("PRAGMA foreign_keys").fetchone()[0] == 1
        referenced_tables = {row["table"] for row in conn.execute(
            "PRAGMA foreign_key_list(import_run_objects)")}
    assert referenced_tables == {"backup_runs"}


def test_init_db_migrates_existing_import_associations_before_file_deletion(tmp_path: Path):
    p = prepare(tmp_path / "vault")
    with db.connect(p.db) as conn:
        conn.execute("PRAGMA foreign_keys=OFF")
        conn.execute("""CREATE TABLE import_run_objects_legacy (
            run_id INTEGER NOT NULL REFERENCES backup_runs(id),
            file_id INTEGER NOT NULL REFERENCES files(id),
            sha256 TEXT NOT NULL,
            size INTEGER NOT NULL,
            source_type TEXT,
            PRIMARY KEY(run_id, file_id)
        )""")
        conn.execute("DROP TABLE import_run_objects")
        conn.execute("ALTER TABLE import_run_objects_legacy RENAME TO import_run_objects")

    report = start_run(p.db, RunReport(source="legacy_fixture", mode="takeout"))
    indexed_file = p.photos / "legacy.jpg"
    indexed_file.write_bytes(b"legacy fixture bytes")
    with db.connect(p.db) as conn:
        object_id = db.upsert_file(conn, sha256=hashlib.sha256(indexed_file.read_bytes()).hexdigest(),
                                   path=indexed_file, size=indexed_file.stat().st_size,
                                   source="photos_takeout", run_id=report.run_id)
        before = tuple(conn.execute(
            "SELECT run_id,file_id,sha256,size,source_type FROM import_run_objects WHERE run_id=?",
            (report.run_id,)).fetchone())
        assert {row["table"] for row in conn.execute(
            "PRAGMA foreign_key_list(import_run_objects)")} == {"backup_runs", "files"}

    db.init_db(p.db)

    with db.connect(p.db) as conn:
        after = tuple(conn.execute(
            "SELECT run_id,file_id,sha256,size,source_type FROM import_run_objects WHERE run_id=?",
            (report.run_id,)).fetchone())
        assert after == before
        assert {row["table"] for row in conn.execute(
            "PRAGMA foreign_key_list(import_run_objects)")} == {"backup_runs"}
        conn.execute("DELETE FROM files WHERE id=?", (object_id,))
        assert tuple(conn.execute(
            "SELECT run_id,file_id,sha256,size,source_type FROM import_run_objects WHERE run_id=?",
            (report.run_id,)).fetchone()) == before


def _mbox_message_with_attachment() -> str:
    message = EmailMessage()
    message["From"] = "Sender <sender@example.invalid>"
    message["To"] = "Receiver <receiver@example.invalid>"
    message["Subject"] = "Synthetic import fixture"
    message["Date"] = "Tue, 14 Nov 2023 22:13:20 +0000"
    message["Message-ID"] = "<synthetic-import@example.invalid>"
    message.set_content("Synthetic message body")
    message.add_attachment(b"synthetic attachment", maintype="application", subtype="octet-stream", filename="fixture.bin")
    return "From sender@example.invalid Tue Nov 14 22:13:20 2023\n" + message.as_string(policy=message.policy.clone(linesep="\n")) + "\n"
