import hashlib
import importlib
import json
import sys


def _payload(*, schema_version=1, logical_path="objects/7", failed_items=0):
    manifest = {
        "schema_version": schema_version,
        "operation_id": 23,
        "operation": "import",
        "source": "photos_takeout",
        "mode": "takeout",
        "started_at": "2026-12-04T12:00:00+00:00",
        "finished_at": "2026-12-04T12:01:00+00:00",
        "status": "completed",
        "run_status": "ok",
        "counts": {
            "captured_objects": 1,
            "imported_items": 1,
            "skipped_duplicates": 0,
            "failed_items": failed_items,
        },
        "objects": [
            {
                "id": 7,
                "logical_path": logical_path,
                "size": 3,
                "sha256": hashlib.sha256(b"abc").hexdigest(),
                "source_type": "photos_takeout",
            }
        ],
    }
    return json.dumps(manifest, ensure_ascii=True, sort_keys=True, separators=(",", ":")).encode()


def test_verifies_v1_import_manifest_without_sqlite(monkeypatch):
    module_name = "localvault.import_manifest_verifier"
    sys.modules.pop(module_name, None)
    with monkeypatch.context() as blocked:
        blocked.setitem(sys.modules, "sqlite3", None)
        verifier = importlib.import_module(module_name)
        payload = _payload()
        digest = hashlib.sha256(payload).hexdigest()

        assert verifier.verify_import_manifest(payload, digest, object_bytes={7: b"abc"}) == {
            "status": "verified",
            "schema_version": 1,
            "operation_id": 23,
            "sha256": digest,
            "object_bytes_verified": True,
        }


def test_reports_missing_import_object_bytes():
    from localvault.import_manifest_verifier import verify_import_manifest

    payload = _payload()
    result = verify_import_manifest(payload, hashlib.sha256(payload).hexdigest(), object_bytes={})

    assert result == {
        "status": "error",
        "error": "object_mismatch",
        "mismatches": [{"code": "object_missing", "logical_path": "objects/7"}],
    }


def test_reports_tampered_import_object_bytes_deterministically():
    from localvault.import_manifest_verifier import verify_import_manifest

    payload = _payload()
    digest = hashlib.sha256(payload).hexdigest()
    first = verify_import_manifest(payload, digest, object_bytes={7: b"abd"})
    second = verify_import_manifest(payload, digest, object_bytes={7: b"abd"})

    assert first == second == {
        "status": "error",
        "error": "object_mismatch",
        "mismatches": [{
            "code": "object_digest_mismatch",
            "logical_path": "objects/7",
            "expected": hashlib.sha256(b"abc").hexdigest(),
            "actual": hashlib.sha256(b"abd").hexdigest(),
        }],
    }


def test_reports_unexpected_substitute_import_objects():
    from localvault.import_manifest_verifier import verify_import_manifest

    payload = _payload()
    result = verify_import_manifest(
        payload, hashlib.sha256(payload).hexdigest(), object_bytes={8: b"abc"}
    )

    assert result == {
        "status": "error",
        "error": "object_mismatch",
        "mismatches": [
            {"code": "object_missing", "logical_path": "objects/7"},
            {"code": "object_unexpected", "logical_path": "objects/8"},
        ],
    }


def test_rejects_tampered_import_manifest_bytes():
    from localvault.import_manifest_verifier import verify_import_manifest

    payload = _payload()
    digest = hashlib.sha256(payload).hexdigest()

    assert verify_import_manifest(payload + b" ", digest) == {
        "status": "error",
        "error": "manifest_digest_mismatch",
    }


def test_rejects_unsupported_import_manifest_schema():
    from localvault.import_manifest_verifier import verify_import_manifest

    payload = _payload(schema_version=2)

    assert verify_import_manifest(payload, hashlib.sha256(payload).hexdigest()) == {
        "status": "error",
        "error": "unsupported_manifest_version",
    }


def test_rejects_import_manifest_with_unbound_logical_path():
    from localvault.import_manifest_verifier import verify_import_manifest

    payload = _payload(logical_path="objects/8")

    assert verify_import_manifest(payload, hashlib.sha256(payload).hexdigest()) == {
        "status": "error",
        "error": "invalid_manifest",
    }


def test_rejects_text_that_cannot_be_encoded_as_utf8():
    from localvault.import_manifest_verifier import verify_import_manifest

    assert verify_import_manifest("\ud800", "a" * 64) == {
        "status": "error",
        "error": "invalid_manifest",
    }


def test_rejects_completed_manifest_with_failed_items():
    from localvault.import_manifest_verifier import verify_import_manifest

    payload = _payload(failed_items=1)

    assert verify_import_manifest(payload, hashlib.sha256(payload).hexdigest()) == {
        "status": "error",
        "error": "invalid_manifest",
    }
