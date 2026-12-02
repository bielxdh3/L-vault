import hashlib
import json
from email.message import EmailMessage
from pathlib import Path

import pytest

from localvault import db
from localvault.cli import prepare
from localvault.gmail_takeout import ingest_gmail_takeout
from localvault.photos import ingest_photos_takeout
from localvault.reports import RunReport, finish_run, start_run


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
