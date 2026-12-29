from __future__ import annotations

import asyncio
import email
import html
import os
import re
import secrets
import ssl
import stat
import time
from datetime import date, datetime, timezone
from email import policy
from email.message import EmailMessage
from pathlib import Path
from typing import Any
from urllib.parse import urlencode

from fastapi import FastAPI, HTTPException, Query, Request
from fastapi.responses import FileResponse, HTMLResponse, JSONResponse, PlainTextResponse, RedirectResponse
from fastapi.staticfiles import StaticFiles
from fastapi.templating import Jinja2Templates
from jinja2 import pass_context
from starlette.middleware.sessions import SessionMiddleware

from . import db
from .backup_score import RestoreEvidence, evaluate_backup_score
from .backup_topology import build_backup_copies
from .config import VaultPaths, load_config, paths
from .auth import SESSION_MAX_AGE, load_auth, verify_password
from .control_panel import control_panel_data, start_background_command
from .clone_roles import PROTECTED_ROLE, SOURCE_ROLE, TARGET_ROLE
from .first_party_data_clone import DataCloneError, FirstPartyDataCloneProvider, MODE_LABEL
from .health import health_snapshot
from .photo_metadata import photo_filter_clauses, photo_filter_options
from .previews import generate_preview
from .locks import BackupLock
from .recovery import latest_restore_drill
from .replica import replica_status
from .scheduler import merge_automation_config
from .timeline_query import query_timeline_page, timeline_filter_options
from .vault_index import cleanup_missing_index_entries, dashboard_data, delete_local_file_and_index, open_in_explorer, safe_vault_path

PACKAGE_DIR = Path(__file__).parent


class TLSConfigurationError(ValueError):
    pass


def validate_tls_files(certfile: Path | str | None, keyfile: Path | str | None) -> tuple[Path, Path]:
    if not certfile or not keyfile:
        raise TLSConfigurationError("TLS requires both a certificate and private key path.")
    cert = _safe_tls_path(Path(certfile), "TLS certificate")
    key = _safe_tls_path(Path(keyfile), "TLS private key")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    try:
        context.load_cert_chain(certfile=str(cert), keyfile=str(key))
    except (OSError, ssl.SSLError, ValueError) as exc:
        raise TLSConfigurationError("TLS certificate/key material is invalid.") from exc
    return cert, key


def _safe_tls_path(path: Path, label: str) -> Path:
    resolved = path.expanduser().resolve(strict=False)
    try:
        info = path.expanduser().lstat()
    except OSError as exc:
        raise TLSConfigurationError(f"{label} is missing or unreadable.") from exc
    reparse = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
    if stat.S_ISLNK(info.st_mode) or bool(getattr(info, "st_file_attributes", 0) & reparse) or not stat.S_ISREG(info.st_mode):
        raise TLSConfigurationError(f"{label} must be a regular file.")
    return resolved


def _clone_role_display(role):
    return {"model": role.model, "masked_serial": f"****{role.serial_suffix}", "size_bytes": role.size_bytes}


_CLONE_EXCLUSION_LABELS = {
    "pagefile.sys": "pagefile.sys (runtime paging file)",
    "hiberfil.sys": "hiberfil.sys (hibernation file)",
    "swapfile.sys": "swapfile.sys (runtime swap file)",
    "windows_vss_metadata": "VSS system metadata",
    "reparse_mount_point_not_followed": "Mount points and junction destinations (not traversed)",
    "boot_or_recovery_partition_not_in_data_clone": "EFI, MSR, and Recovery partitions (outside data-clone scope)",
    "other": "Other recorded exclusions",
}


def _clone_exclusion_summary(value):
    counts: dict[str, int] = {}

    def add(category, count=1):
        if category not in _CLONE_EXCLUSION_LABELS:
            category = "other"
        counts[category] = counts.get(category, 0) + count

    if isinstance(value, dict):
        for category, count in value.items():
            if isinstance(count, int) and not isinstance(count, bool) and count > 0:
                add(str(category), count)
    elif isinstance(value, (list, tuple)):
        for item in value:
            if not isinstance(item, dict):
                add("other")
                continue
            path_name = str(item.get("path", "")).replace("\\", "/").rsplit("/", 1)[-1].casefold()
            reason = str(item.get("reason", "other"))
            add(path_name if path_name in {"pagefile.sys", "hiberfil.sys", "swapfile.sys"} else reason)

    return [
        {"label": _CLONE_EXCLUSION_LABELS[category], "count": counts[category]}
        for category in sorted(counts)
    ]


def _clone_source_encryption(value):
    if not isinstance(value, dict) or not value:
        return "unknown"
    statuses = []
    for item in value.values():
        if item == "unknown_not_reported" or not isinstance(item, str):
            return "unknown"
        parts = [part.casefold().replace(" ", "") for part in item.split(":")]
        if len(parts) != 3 or parts[2] not in {"unlocked", "0"}:
            return "unknown"
        if parts[0] not in {"fullyencrypted", "fullydecrypted", "decrypted"}:
            return "unknown"
        statuses.append(parts[0])
    if statuses and all(item in {"fullydecrypted", "decrypted"} for item in statuses):
        return "unencrypted"
    if statuses and all(item == "fullyencrypted" for item in statuses):
        return "encrypted_unlocked"
    return "unknown"


def _gallery_date_group(value: Any) -> tuple[str, str, str]:
    """Return a stable key, label, and precision for a stored media date."""
    match = re.match(r"^(\d{4})(?:[-:](\d{2})(?:[-:](\d{2}))?)?(?:[T\s].*)?$", str(value or "").strip())
    if not match:
        return "unknown", "Data n\u00e3o identificada", "unknown"

    year, month, day = match.groups()
    if not month:
        return year, year, "year"
    try:
        parsed = date(int(year), int(month), int(day or 1))
    except ValueError:
        return "unknown", "Data n\u00e3o identificada", "unknown"
    if not day:
        return parsed.strftime("%Y-%m"), parsed.strftime("%m/%Y"), "month"
    return parsed.isoformat(), parsed.strftime("%d/%m/%Y"), "day"


def _clone_status_for_owner(value):
    """Keep status responses to owner-facing summaries; never expose worker paths or disk selectors."""
    value = value if isinstance(value, dict) else {}
    state = str(value.get("state", "unknown"))
    if state not in {"ready", "starting", "precheck", "snapshot", "target_prepare", "copy", "verify", "cleanup", "cancelling", "complete", "failed", "blocked", "cancelled", "partial"}:
        state = "unknown"
    phase = str(value.get("phase", "PRECHECK"))
    if phase not in {"PRECHECK", "SNAPSHOT", "TARGET_PREPARE", "COPY", "VERIFY", "CLEANUP", "COMPLETE"}:
        phase = "PRECHECK"
    progress = value.get("progress") if isinstance(value.get("progress"), dict) else {}
    progress = {
        key: progress[key]
        for key in ("files", "bytes", "expected_files", "expected_bytes", "speed_bytes_per_second", "eta_seconds")
        if isinstance(progress.get(key), int) and not isinstance(progress.get(key), bool) and progress[key] >= 0
    }
    raw_result = value.get("result") if isinstance(value.get("result"), dict) else {}
    raw_exclusions = raw_result.get("exclusions", value.get("exclusions", value.get("excluded_partitions", [])))
    exclusion_summary = _clone_exclusion_summary(raw_exclusions)
    target_encryption = raw_result.get("target_encryption")
    safe_metadata_limits = {
        "NTFS hard-link relationships are copied as independent files.",
        "ACL, owner, audit data, alternate streams, and extended attributes are requested from Robocopy's backup mode but are not independently read back.",
        "Filesystem compression state is compared through attributes; compression allocation is not independently inspected.",
    }
    source_encryption = raw_result.get("source_encryption")
    if not isinstance(source_encryption, str) or source_encryption not in {"unencrypted", "encrypted_unlocked", "unknown"}:
        source_encryption = "unknown"
    result = {
        "verified": bool(raw_result.get("verified")),
        "file_count": raw_result.get("file_count") if isinstance(raw_result.get("file_count"), int) else None,
        "logical_bytes": raw_result.get("logical_bytes") if isinstance(raw_result.get("logical_bytes"), int) else None,
        "bootability": "not_applicable_data_clone",
        "target_encryption": target_encryption if isinstance(target_encryption, str) and target_encryption in {"unencrypted", "encrypted", "unknown"} else "unknown",
        "source_encryption": source_encryption,
        "exclusion_count": sum(item["count"] for item in exclusion_summary),
        "exclusions": exclusion_summary,
        "metadata_limits": [item for item in raw_result.get("metadata_limits", []) if isinstance(item, str) and item in safe_metadata_limits][:6]
        if isinstance(raw_result.get("metadata_limits"), list) else [],
    }
    message = {
        "ready": "Clone has not started.",
        "starting": "Starting clone…",
        "precheck": "Checking disk identities…",
        "snapshot": "Preparing a consistent source view…",
        "target_prepare": "Preparing the target…",
        "copy": "Copying data…",
        "verify": "Verifying the copy…",
        "cleanup": "Cleaning up…",
        "cancelling": "Cancellation requested…",
        "complete": "Clone complete.",
        "blocked": "L-vault stopped the operation at a safety check. Review the local operation details.",
        "failed": "The clone failed. Review the local operation details before trying again.",
        "partial": "The target may contain an incomplete clone. Review it before any retry.",
        "cancelled": "The clone was cancelled; the target may be incomplete.",
        "unknown": "Clone status is unavailable.",
    }.get(state, "Clone status is unavailable.")
    return {
        "state": state,
        "phase": phase,
        "mode": MODE_LABEL,
        "bootable": False,
        "source": _clone_role_display(SOURCE_ROLE),
        "target": _clone_role_display(TARGET_ROLE),
        "protected": _clone_role_display(PROTECTED_ROLE),
        "progress": progress,
        "result": result,
        "target_destroyed": bool(value.get("target_destroyed")),
        "vss_recovery_required": bool(value.get("vss_recovery_required")),
        "created_at": value.get("created_at") if isinstance(value.get("created_at"), str) else "",
        "updated_at": value.get("updated_at") if isinstance(value.get("updated_at"), str) else "",
        "message": message,
    }


def _safe_clone_error(exc: Exception) -> str:
    state = str(getattr(exc, "state", ""))
    return {
        "blocked_confirmation": "Digite CLONE para autorizar o apagamento do disco Seagate.",
        "blocked_backend": "Os requisitos de clonagem do Windows não estão disponíveis.",
        "blocked_cancel_too_late": "A preparação do destino já começou; o cancelamento não é mais seguro.",
        "blocked_active_job": "Há uma clonagem anterior ativa ou incompleta. Revise o estado antes de iniciar outra.",
        "blocked_vss_recovery": "O snapshot anterior do Windows precisa ser limpo antes de iniciar outra clonagem.",
        "blocked_elevation": "O Windows não concedeu a permissão necessária. O destino não foi alterado.",
        "blocked_audit": "O L-vault não conseguiu validar o estado de auditoria da clonagem. Nenhuma operação foi iniciada.",
        "blocked_identity": "O L-vault não conseguiu confirmar de forma única os discos de origem, destino e proteção. Nenhuma operação foi iniciada.",
        "partial": "O destino pode conter uma clonagem incompleta. Revise-o antes de tentar novamente.",
        "failed": "A clonagem falhou. Revise os detalhes locais da operação antes de tentar novamente.",
    }.get(state, "O L-vault não conseguiu iniciar a clonagem. Revise a prontidão dos discos e os detalhes locais da operação.")


def recovery_dashboard_data(p: VaultPaths) -> dict[str, Any]:
    health = health_snapshot(p)
    with db.connect(p.db) as conn:
        incomplete_runs = conn.execute(
            """SELECT id,source,mode,status,started_at,finished_at,failed_count
            FROM backup_runs WHERE status IN ('running','warning','failed','interrupted')
            ORDER BY id DESC LIMIT 10"""
        ).fetchall()
        synthetic_test = conn.execute(
            """SELECT id,source,mode,status,started_at,finished_at,failed_count
            FROM backup_runs WHERE source='synthetic' AND mode='recovery'
            ORDER BY id DESC LIMIT 1"""
        ).fetchone()
    metrics = health["metrics"]
    freshness = metrics["recovery_freshness"]
    copies, topology_copies, topology_config_errors = build_backup_copies(
        load_config(p.root).get("backup_topology"),
        freshness,
        metrics.get("replica"),
        local_reachable=p.root.is_dir(),
    )
    restore_summary, restore_evidence = _restore_drill_dashboard_summary(
        latest_restore_drill(p.root), freshness["sources"]["restore_drill"]
    )
    as_of = datetime.now(timezone.utc)
    return {
        "freshness": freshness,
        "filesystem": metrics["filesystem"],
        "minimum_free_gb": health["minimum_free_gb"],
        "stale_interrupted_run_count": metrics["stale_interrupted_run_count"],
        "incomplete_runs": [dict(row) for row in incomplete_runs],
        "latest_synthetic_test": dict(synthetic_test) if synthetic_test else None,
        "restore_drill": restore_summary,
        "topology_copies": topology_copies,
        "topology_config_errors": topology_config_errors,
        "resilience_score": evaluate_backup_score(copies, restore_evidence, as_of=as_of),
    }


def _restore_drill_dashboard_summary(
    record: dict[str, object] | None,
    freshness_source: dict[str, Any],
) -> tuple[dict[str, Any], RestoreEvidence | None]:
    """Expose only validated durable evidence that matches the freshness snapshot."""
    freshness_evidence = freshness_source.get("evidence")
    freshness_evidence = freshness_evidence if isinstance(freshness_evidence, dict) else {}
    snapshot_record = freshness_evidence.get("source_evidence")
    snapshot_record = snapshot_record if isinstance(snapshot_record, dict) else {}
    record_fixture = record.get("fixture") if isinstance(record, dict) else None
    record_evidence = record.get("evidence") if isinstance(record, dict) else None
    record_fixture = record_fixture if isinstance(record_fixture, dict) else {}
    record_evidence = record_evidence if isinstance(record_evidence, dict) else {}
    run_id = record_evidence.get("run_id")
    durable_record = (
        isinstance(record, dict)
        and freshness_evidence.get("evidence_type") == "durable"
        and snapshot_record.get("run_id") == run_id
        and isinstance(run_id, str)
        and bool(run_id.strip())
        and record_fixture.get("synthetic") is False
        and record_fixture.get("real_backup") is True
        and record_fixture.get("temporary") is True
        and record_fixture.get("bounded") is True
        and record_evidence.get("synthetic") is False
        and record_evidence.get("persisted") is True
    )
    synthetic = freshness_evidence.get("evidence_type") == "synthetic"
    if not durable_record:
        summary = {"status": "unknown", "verified_count": 0, "failure_summary": None, "synthetic": synthetic}
        return summary, None

    assert isinstance(record, dict)
    status = record.get("status")
    freshness_status = freshness_source.get("status")
    summary = {"status": "unknown", "verified_count": 0, "failure_summary": None, "synthetic": False}
    restore_evidence: RestoreEvidence | None = None
    if status == "failed":
        summary["status"] = "failed"
        restore_evidence = RestoreEvidence(status="failed")
        failures = record.get("failures")
        first_failure = next((item for item in failures if isinstance(item, dict)), None) if isinstance(failures, list) else None
        if first_failure is not None:
            stage = first_failure.get("stage")
            file_class = first_failure.get("file_class")
            if isinstance(stage, str) and re.fullmatch(r"[a-z][a-z0-9-]{0,39}", stage):
                if isinstance(file_class, str) and re.fullmatch(r"[a-z][a-z0-9-]{0,39}", file_class):
                    summary["failure_summary"] = f"Failed stage: {stage} ({file_class})"
                else:
                    summary["failure_summary"] = f"Failed stage: {stage}"
    elif status == "passed" and freshness_status in {"current", "stale"}:
        timestamp = freshness_source.get("timestamp")
        parsed_timestamp = None
        if isinstance(timestamp, str):
            try:
                parsed_timestamp = datetime.fromisoformat(timestamp.replace("Z", "+00:00"))
            except ValueError:
                parsed_timestamp = None
        if parsed_timestamp is not None and parsed_timestamp.tzinfo is not None and parsed_timestamp.utcoffset() is not None:
            summary["status"] = "passed" if freshness_status == "current" else "stale"
            sample = record.get("selected_sample")
            if isinstance(sample, dict) and type(sample.get("count")) is int and sample["count"] >= 0:
                summary["verified_count"] = sample["count"]
            restore_evidence = RestoreEvidence(status="passed", last_drill_at=parsed_timestamp)
    return summary, restore_evidence


def _first_party_clone_page(request: Request, templates: Jinja2Templates, value: dict):
    status = _clone_status_for_owner(value)
    return templates.TemplateResponse(
        request,
        "disk_clone.html",
        {
            "source_display": status["source"],
            "target_display": status["target"],
            "protected_display": status["protected"],
            "clone_mode": status["mode"],
            "status": status,
            "ready": bool(value.get("ready")) and not status["vss_recovery_required"] and status["state"] not in {"starting", "precheck", "snapshot", "target_prepare", "copy", "verify", "cleanup", "cancelling", "partial"},
            "readiness_message": (
                "Clean up the interrupted Windows snapshot before starting another clone."
                if status["vss_recovery_required"]
                else "Ready. L-vault will prepare the clone and ask Windows for permission when you start."
                if value.get("ready") and value.get("runtime_install_required")
                else "Ready. L-vault will recheck all three physical disks before it erases the target."
                if value.get("ready")
                else str(value.get("preflight_blocker") or "L-vault could not confirm all required disk identities. Cloning is disabled.")
            ),
            "request": request,
        },
    )


def _same_origin(request: Request, origin: str) -> bool:
    from urllib.parse import urlsplit
    parsed = urlsplit(origin)
    if parsed.scheme not in {"http", "https"} or not parsed.hostname:
        return False
    request_host = request.url.hostname
    request_port = request.url.port or (443 if request.url.scheme == "https" else 80)
    origin_port = parsed.port or (443 if parsed.scheme == "https" else 80)
    return parsed.scheme == request.url.scheme and parsed.hostname == request_host and origin_port == request_port


def create_app(root: Path | None = None, https_enabled: bool | None = None, data_clone_provider=None) -> FastAPI:
    p = paths(root or Path(load_config()["vault_root"]))
    viewer_config = load_config(p.root).get("viewer", {})
    secure_session = bool(viewer_config.get("tls_enabled", False) if https_enabled is None else https_enabled)
    app = FastAPI(title="LocalVault Backup Manager")
    app.state.data_clone_provider = data_clone_provider or FirstPartyDataCloneProvider(p.root)
    templates = Jinja2Templates(directory=str(PACKAGE_DIR / "templates"))

    @pass_context
    def csrf_token(context):
        return getattr(context.get("request").state, "csrf_token", "")

    templates.env.globals["csrf_token"] = csrf_token
    app.mount("/static", StaticFiles(directory=str(PACKAGE_DIR / "static")), name="static")

    @app.middleware("http")
    async def require_authentication(request: Request, call_next):
        path = request.url.path
        if path.startswith("/static") or path == "/login":
            return await call_next(request)
        record = load_auth(p.root)
        session = request.session
        valid = bool(record and session.get("session_version") == record["session_version"] and session.get("authenticated_at"))
        if not valid:
            accepts = request.headers.get("accept", "")
            if path == "/file" or request.method != "GET" or ("text/html" not in accepts and accepts != "*/*"):
                return PlainTextResponse("Authentication required.", status_code=401)
            return RedirectResponse("/login", status_code=303)
        request.state.csrf_token = session.get("csrf_token", "")
        if request.method in {"POST", "PUT", "PATCH", "DELETE"}:
            origin = request.headers.get("origin")
            if origin and not _same_origin(request, origin):
                return PlainTextResponse("Origin check failed.", status_code=403)
            token = request.headers.get("x-csrf-token", "")
            if not token:
                body = (await request.body()).decode("utf-8", "replace")
                from urllib.parse import parse_qs
                token = parse_qs(body).get("csrf_token", [""])[0]
            if not isinstance(token, str) or not request.state.csrf_token or not secrets.compare_digest(token, request.state.csrf_token):
                return PlainTextResponse("Invalid CSRF token.", status_code=403)
        return await call_next(request)

    initial_auth = load_auth(p.root)
    app.add_middleware(SessionMiddleware, secret_key=(initial_auth or {}).get("session_secret", secrets.token_urlsafe(48)), max_age=SESSION_MAX_AGE, same_site="strict", https_only=secure_session)

    @app.get("/login", response_class=HTMLResponse)
    def login_page(request: Request):
        return templates.TemplateResponse(request, "login.html", {"error": "Authentication is not configured." if not load_auth(p.root) else ""})

    @app.post("/login")
    async def login(request: Request):
        from urllib.parse import parse_qs
        password = parse_qs((await request.body()).decode("utf-8", "replace")).get("password", [""])[0]
        record = load_auth(p.root)
        if not verify_password(record, password):
            return templates.TemplateResponse(request, "login.html", {"error": "Senha invalida."}, status_code=401)
        request.session.clear()
        request.session.update({"session_version": record["session_version"], "authenticated_at": int(time.time()), "csrf_token": secrets.token_urlsafe(32)})
        return RedirectResponse("/", status_code=303)

    @app.post("/logout")
    def logout(request: Request):
        request.session.clear()
        return RedirectResponse("/login", status_code=303)

    @app.get("/", response_class=HTMLResponse)
    def dashboard(request: Request):
        data = dashboard_data(p)
        data["request"] = request
        data["recovery"] = recovery_dashboard_data(p)
        data["resilience_score"] = data["recovery"]["resilience_score"]
        data["backup_choices"] = {
            "photos-ingest-takeout": "Importar Takeout/Fotos",
            "backup-gmail-api": "Somente Gmail",
            "daily-backup": "Tudo: Gmail, fotos e Takeout",
        }
        return templates.TemplateResponse(request, "dashboard.html", data)

    @app.get("/control", response_class=HTMLResponse)
    def control(request: Request):
        data = control_panel_data(p)
        data["request"] = request
        return templates.TemplateResponse(request, "control.html", data)

    @app.get("/setup", response_class=HTMLResponse)
    def setup_page(request: Request):
        return templates.TemplateResponse(request, "setup.html", {"setup": _setup_page_data(p), "request": request})

    @app.get("/restore", response_class=HTMLResponse)
    def restore_page(request: Request):
        with db.connect(p.db) as conn:
            indexed_count = int(conn.execute("SELECT COUNT(*) FROM files").fetchone()[0])
        return templates.TemplateResponse(
            request,
            "restore.html",
            {"indexed_count": indexed_count, "request": request},
        )

    @app.get("/replica", response_class=HTMLResponse)
    def replica_page(request: Request):
        return templates.TemplateResponse(request, "replica.html", {"replica": replica_status(p), "request": request})

    @app.get("/disk-clone", response_class=HTMLResponse)
    def disk_clone_page(request: Request):
        provider = app.state.data_clone_provider
        status = {}
        monitor_ok = True
        try:
            status = provider.monitor()
            if not isinstance(status, dict):
                status = {}
                monitor_ok = False
        except Exception:
            status = {"state": "unknown"}
            status["ready"] = False
            monitor_ok = False
        if monitor_ok:
            try:
                preflight = provider.preflight()
                status["ready"] = isinstance(preflight, dict) and preflight.get("ready") is True
                status["preflight_blocker"] = str(preflight.get("blocker", "")) if isinstance(preflight, dict) else ""
                status["runtime_install_required"] = bool(preflight.get("runtime_install_required")) if isinstance(preflight, dict) else False
            except Exception:
                status["ready"] = False
                status["preflight_blocker"] = "Preflight is unavailable."
        return _first_party_clone_page(request, templates, status)

    @app.get("/disk-clone/status")
    def disk_clone_status():
        try:
            status = app.state.data_clone_provider.monitor()
        except Exception:
            status = {"state": "unknown"}
        return JSONResponse(_clone_status_for_owner(status))

    @app.post("/disk-clone/start")
    async def disk_clone_start(request: Request):
        form = await request.form()
        if form.get("confirmation") != "CLONE":
            return JSONResponse({"error": "Type CLONE to authorize erasing the Seagate target."}, status_code=400)
        try:
            await asyncio.to_thread(app.state.data_clone_provider.launch, confirmation="CLONE")
            return JSONResponse(_clone_status_for_owner(app.state.data_clone_provider.monitor()), status_code=202)
        except Exception as exc:
            return JSONResponse({"error": _safe_clone_error(exc)}, status_code=409)

    @app.post("/disk-clone/cancel")
    def disk_clone_cancel():
        try:
            app.state.data_clone_provider.cancel()
            return JSONResponse(_clone_status_for_owner(app.state.data_clone_provider.monitor()), status_code=202)
        except Exception as exc:
            return JSONResponse({"error": _safe_clone_error(exc)}, status_code=409)

    @app.post("/disk-clone/recover-vss")
    def disk_clone_recover_vss():
        try:
            app.state.data_clone_provider.recover_vss()
            return JSONResponse(_clone_status_for_owner(app.state.data_clone_provider.monitor()), status_code=202)
        except Exception as exc:
            return JSONResponse({"error": _safe_clone_error(exc)}, status_code=409)

    @app.post("/control/run")
    def control_run(command: str = Query(...)):
        try:
            start_background_command(p, command)
        except ValueError:
            raise HTTPException(400)
        return RedirectResponse("/control", status_code=303)

    @app.get("/backups", response_class=HTMLResponse)
    def backups_page(request: Request):
        with db.connect(p.db) as conn:
            runs = conn.execute("SELECT * FROM backup_runs ORDER BY id DESC LIMIT 20").fetchall()
        backup_choices = {
            "photos-ingest-takeout": "Importar Takeout/Fotos",
            "backup-gmail-api": "Somente Gmail",
            "daily-backup": "Tudo: Gmail, fotos e Takeout",
            "verify": "Verificar cofre",
        }
        return templates.TemplateResponse(request, "backups.html", {"runs": runs, "backup_choices": backup_choices})

    @app.post("/dashboard/backup-now")
    def dashboard_backup_now():
        start_background_command(p, "photos-ingest-takeout")
        return RedirectResponse("/", status_code=303)

    @app.get("/dashboard/backup-now")
    def dashboard_backup_now_get():
        return RedirectResponse("/", status_code=303)

    @app.post("/dashboard/run-backup")
    def dashboard_run_backup(command: str = Query("photos-ingest-takeout")):
        try:
            start_background_command(p, command)
        except ValueError:
            raise HTTPException(400)
        return RedirectResponse("/", status_code=303)

    @app.post("/maintenance/cleanup-missing")
    def cleanup_missing():
        try:
            with BackupLock(p.logs / "localvault_backup.lock"):
                cleanup_missing_index_entries(p)
        except RuntimeError as exc:
            raise HTTPException(409, str(exc))
        return RedirectResponse("/control", status_code=303)

    @app.post("/actions/open-folder")
    def open_folder(path: str = Query(...)):
        try:
            target = safe_vault_path(p.root, path, require_vault=True)
            open_in_explorer(p.root, target)
        except ValueError:
            raise HTTPException(403)
        return RedirectResponse("/", status_code=303)

    @app.post("/actions/delete-file")
    def delete_file(path: str = Query(...)):
        try:
            with BackupLock(p.logs / "localvault_backup.lock"):
                delete_local_file_and_index(p, Path(path))
        except ValueError:
            raise HTTPException(403)
        except RuntimeError as exc:
            raise HTTPException(409, str(exc))
        except OSError as exc:
            raise HTTPException(409, str(exc))
        return RedirectResponse("/", status_code=303)

    @app.get("/gmail", response_class=HTMLResponse)
    def gmail_page(
        request: Request,
        q: str = "",
        sender: str = "",
        date_from: str = "",
        date_to: str = "",
        has_attachments: bool = False,
        page: int = 1,
    ):
        clauses, params = [], []
        if q:
            clauses.append("(m.sender LIKE ? OR m.subject LIKE ? OR m.snippet LIKE ?)")
            params += [f"%{q}%", f"%{q}%", f"%{q}%"]
        if sender:
            clauses.append("m.sender LIKE ?")
            params.append(f"%{sender}%")
        if date_from:
            clauses.append("m.message_date >= ?")
            params.append(date_from)
        if date_to:
            clauses.append("m.message_date <= ?")
            params.append(date_to + " 23:59:59")
        where = "WHERE " + " AND ".join(clauses) if clauses else ""
        having = "HAVING COUNT(a.id) > 0" if has_attachments else ""
        with db.connect(p.db) as conn:
            rows = conn.execute(
                f"""
                SELECT m.*, COUNT(a.id) AS attachment_count
                FROM gmail_messages m
                LEFT JOIN gmail_attachments a ON a.gmail_message_id=m.id
                {where}
                GROUP BY m.id
                {having}
                ORDER BY m.message_date DESC, m.id DESC
                LIMIT 80 OFFSET ?
                """,
                (*params, max(0, page - 1) * 80),
            ).fetchall()
        items = []
        for row in rows:
            item = _clean_email_row(dict(row))
            item["exists"] = bool(item["eml_path"] and Path(item["eml_path"]).exists())
            items.append(item)
        return templates.TemplateResponse(
            request,
            "gmail.html",
            {
                "rows": items,
                "q": q,
                "sender": sender,
                "date_from": date_from,
                "date_to": date_to,
                "has_attachments": has_attachments,
                "page": page,
            },
        )

    @app.get("/gmail/{message_id}", response_class=HTMLResponse)
    def gmail_message(request: Request, message_id: int):
        with db.connect(p.db) as conn:
            msg = conn.execute("SELECT * FROM gmail_messages WHERE id=?", (message_id,)).fetchone()
            attachments = conn.execute("SELECT * FROM gmail_attachments WHERE gmail_message_id=?", (message_id,)).fetchall()
            stored_body = conn.execute("SELECT * FROM gmail_bodies WHERE gmail_message_id=?", (message_id,)).fetchone()
        if not msg:
            raise HTTPException(404)
        body = _stored_email_body(stored_body) if stored_body else (_email_body(Path(msg["eml_path"])) if msg["eml_path"] else {"mode": "text", "content": ""})
        message = _clean_email_row(dict(msg))
        message["exists"] = bool(message["eml_path"] and Path(message["eml_path"]).exists())
        attachment_items = []
        for item in attachments:
            attachment = dict(item)
            attachment["filename"] = html.unescape(str(attachment.get("filename") or ""))
            attachment["exists"] = bool(attachment["path"] and Path(attachment["path"]).exists())
            attachment_items.append(attachment)
        return templates.TemplateResponse(request, "gmail_message.html", {"message": message, "attachments": attachment_items, "body": body})

    @app.get("/photos")
    def photos_redirect():
        return RedirectResponse("/fotos", status_code=307)

    @app.get("/fotos", response_class=HTMLResponse)
    def photos_page(
        request: Request,
        q: str = "",
        media_type: str = "",
        album: str = "",
        camera: str = Query("", alias="camera"),
        location: str = Query("", alias="location"),
        date_from: str = "",
        date_to: str = "",
        sort: str = "date_desc",
        layout: str = "auto",
        page: int = Query(1, ge=1),
    ):
        clauses, params = [], []
        camera = camera.strip()
        location = location.strip()
        if q:
            clauses.append("(filename LIKE ? OR album LIKE ? OR creation_date LIKE ? OR google_metadata_date LIKE ?)")
            params += [f"%{q}%", f"%{q}%", f"%{q}%", f"%{q}%"]
        if media_type:
            clauses.append("media_type=?")
            params.append(media_type)
        if album:
            clauses.append("album LIKE ?")
            params.append(f"%{album}%")
        if date_from:
            clauses.append("COALESCE(creation_date, google_metadata_date, exif_date, imported_at) >= ?")
            params.append(date_from)
        if date_to:
            clauses.append("COALESCE(creation_date, google_metadata_date, exif_date, imported_at) <= ?")
            params.append(date_to + " 23:59:59")
        order_by = {
            "date_asc": "COALESCE(creation_date, google_metadata_date, exif_date, imported_at) ASC",
            "name_asc": "filename ASC",
            "name_desc": "filename DESC",
            "size_desc": "file_size DESC",
            "size_asc": "file_size ASC",
        }.get(sort, "COALESCE(creation_date, google_metadata_date, exif_date, imported_at) DESC")
        order_by += ", id ASC"
        layout = layout if layout in {"auto", "three", "four", "five", "compact"} else "auto"
        page_size = 80
        with db.connect(p.db) as conn:
            filter_options = photo_filter_options(conn)
            try:
                metadata_clauses, metadata_params = photo_filter_clauses(
                    conn,
                    camera=camera or None,
                    location=location or None,
                )
            except ValueError as exc:
                raise HTTPException(status_code=422, detail=str(exc)) from exc
            clauses.extend(metadata_clauses)
            params.extend(metadata_params)
            where = "WHERE " + " AND ".join(clauses) if clauses else ""
            total = int(conn.execute(f"SELECT COUNT(*) FROM photo_items {where}", params).fetchone()[0])
            last_page = max(1, (total + page_size - 1) // page_size)
            if page > last_page:
                return RedirectResponse(
                    f"/fotos?{urlencode({'q': q, 'media_type': media_type, 'album': album, 'camera': camera, 'location': location, 'date_from': date_from, 'date_to': date_to, 'sort': sort, 'layout': layout, 'page': last_page})}",
                    status_code=303,
                )
            rows = conn.execute(
                f"SELECT * FROM photo_items {where} ORDER BY {order_by} LIMIT ? OFFSET ?",
                (*params, page_size, (page - 1) * page_size),
            ).fetchall()
            albums = [
                row["album"]
                for row in conn.execute("SELECT DISTINCT album FROM photo_items WHERE album IS NOT NULL AND album != '' ORDER BY album LIMIT 80").fetchall()
            ]
        items = []
        for row in rows:
            item = {**dict(row), "exists": bool(row["path"] and Path(row["path"]).exists())}
            date_value = next(
                (item.get(key) for key in ("creation_date", "google_metadata_date", "exif_date", "imported_at") if item.get(key)),
                None,
            )
            item["gallery_date_group"], item["gallery_date_label"], item["gallery_date_precision"] = _gallery_date_group(date_value)
            items.append(item)
        filters = {
            "q": q,
            "media_type": media_type,
            "album": album,
            "camera": camera,
            "location": location,
            "date_from": date_from,
            "date_to": date_to,
            "sort": sort,
            "layout": layout,
        }
        previous_url = f"/fotos?{urlencode({**filters, 'page': page - 1})}" if page > 1 else None
        next_url = f"/fotos?{urlencode({**filters, 'page': page + 1})}" if page < last_page else None
        return templates.TemplateResponse(
            request,
            "fotos.html",
            {
                "rows": items,
                "q": q,
                "media_type": media_type,
                "album": album,
                "albums": albums,
                "camera": camera,
                "location": location,
                "cameras": filter_options.cameras,
                "locations": filter_options.locations,
                "camera_available": filter_options.camera_available,
                "location_available": filter_options.location_available,
                "date_from": date_from,
                "date_to": date_to,
                "sort": sort,
                "group_by_date": sort in {"date_asc", "date_desc"},
                "layout": layout,
                "page": page,
                "page_size": page_size,
                "total": total,
                "last_page": last_page,
                "previous_url": previous_url,
                "next_url": next_url,
            },
        )

    @app.get("/fotos/{item_id}", response_class=HTMLResponse)
    def photo_detail(request: Request, item_id: int):
        with db.connect(p.db) as conn:
            row = conn.execute("SELECT * FROM photo_items WHERE id=?", (item_id,)).fetchone()
        if not row:
            raise HTTPException(404)
        item = {**dict(row), "exists": bool(row["path"] and Path(row["path"]).exists())}
        return templates.TemplateResponse(request, "foto_detail.html", {"item": item})

    @app.get("/timeline", response_class=HTMLResponse)
    def timeline_page(
        request: Request,
        page: int = Query(1, ge=1),
        source_filter: str = Query("", alias="source"),
        media_filter: str = Query("", alias="media_type"),
        date_from: date | None = None,
        date_to: date | None = None,
        person: str = "",
        location_filter: str = Query("", alias="location"),
    ):
        if date_from is not None and date_to is not None and date_from > date_to:
            raise HTTPException(422, "date_from must not be after date_to")
        page_size = 20
        with db.connect(p.db) as conn:
            options = timeline_filter_options(conn)
            if location_filter.strip() and not options.location_available:
                raise HTTPException(422, "location filter requires catalog location metadata")
            timeline = query_timeline_page(
                conn,
                source=source_filter.strip() or None,
                media_type=media_filter.strip() or None,
                date_from=date_from,
                date_to=date_to,
                entity=person.strip().casefold() or None,
                location=location_filter.strip() or None,
                page=page,
                page_size=page_size,
            )
        filters = {
            key: value
            for key, value in (
                ("source", source_filter.strip()),
                ("media_type", media_filter.strip()),
                ("date_from", date_from.isoformat() if date_from else ""),
                ("date_to", date_to.isoformat() if date_to else ""),
                ("person", person.strip()),
                ("location", location_filter.strip()),
            )
            if value
        }
        last_page = max(1, (timeline.total + page_size - 1) // page_size)
        if page > last_page:
            return RedirectResponse(f"/timeline?{urlencode({'page': last_page, **filters})}", status_code=303)
        previous_url = f"/timeline?{urlencode({'page': page - 1, **filters})}" if page > 1 else None
        next_url = f"/timeline?{urlencode({'page': page + 1, **filters})}" if page * page_size < timeline.total else None
        return templates.TemplateResponse(
            request,
            "timeline.html",
            {
                "items": timeline.items,
                "total": timeline.total,
                "page": timeline.page,
                "range_start": (page - 1) * page_size + 1 if timeline.total else 0,
                "range_end": min(page * page_size, timeline.total),
                "has_previous": page > 1,
                "has_next": page * page_size < timeline.total,
                "previous_url": previous_url,
                "next_url": next_url,
                "source": source_filter.strip(),
                "media_type": media_filter.strip(),
                "date_from": date_from.isoformat() if date_from else "",
                "date_to": date_to.isoformat() if date_to else "",
                "person": person.strip(),
                "sources": options.sources,
                "media_types": options.media_types,
                "location_available": options.location_available,
                "location": location_filter.strip(),
            },
        )

    @app.get("/reports", response_class=HTMLResponse)
    def reports_page(request: Request):
        with db.connect(p.db) as conn:
            runs = conn.execute("SELECT * FROM backup_runs ORDER BY id DESC LIMIT 50").fetchall()
            errors = conn.execute("SELECT * FROM import_errors ORDER BY id DESC LIMIT 100").fetchall()
        return templates.TemplateResponse(request, "reports.html", {"runs": runs, "errors": errors})

    @app.get("/preview/{item_id}")
    def photo_preview(item_id: int):
        with db.connect(p.db) as conn:
            row = conn.execute("SELECT path, media_type FROM photo_items WHERE id=?", (item_id,)).fetchone()
        if not row:
            raise HTTPException(404)
        media_type = str(row["media_type"] or "").strip().lower()
        if media_type not in {"photo", "video"}:
            raise HTTPException(415, "Preview is unavailable for this media type.")
        try:
            source = safe_vault_path(p.root, str(row["path"] or ""), require_vault=True)
            source_value = os.path.abspath(os.path.realpath(os.fspath(source)))
            vault_root = os.path.abspath(os.path.realpath(os.fspath(p.root / "vault")))
            if not source_value.startswith(os.path.join(vault_root, "")):
                raise ValueError("Path is outside the Vault storage folder.")
        except ValueError:
            raise HTTPException(403)
        if not os.path.exists(source_value) or not os.path.isfile(source_value):
            raise HTTPException(404)
        preview = generate_preview(Path(source_value), p.root / "cache" / "previews", media_type)
        if preview is None:
            raise HTTPException(415, "Preview is unavailable for this file.")
        return FileResponse(
            preview,
            media_type="image/jpeg",
            headers={"Cache-Control": "private, no-store", "X-Content-Type-Options": "nosniff"},
        )

    @app.get("/file")
    def file(path: str = Query(...)):
        try:
            requested = safe_vault_path(p.root, path, require_vault=True)
            requested_value = os.path.abspath(os.path.realpath(os.fspath(requested)))
            vault_root = os.path.abspath(os.path.realpath(os.fspath(p.root / "vault")))
            if not requested_value.startswith(os.path.join(vault_root, "")):
                raise ValueError("Path is outside the Vault storage folder.")
        except ValueError:
            raise HTTPException(403)
        if not os.path.exists(requested_value) or not os.path.isfile(requested_value):
            raise HTTPException(404)
        return FileResponse(requested_value)

    return app


def _count(conn, table: str) -> int:
    return int(conn.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0])


def _setup_page_data(p) -> dict:
    cfg = load_config(p.root)
    viewer = cfg.get("viewer", {})
    gmail = cfg.get("gmail", {})
    sources = cfg.get("source_sync", {}).get("google_takeout_sources", [])
    automation = merge_automation_config(cfg.get("automation", {}))
    tasks = []
    for key, task in automation.get("tasks", {}).items():
        if task.get("enabled", True):
            tasks.append({
                "name": str(task.get("name", key)),
                "frequency": str(task.get("frequency", "daily")),
                "time": str(task.get("time", "03:00")),
            })
    return {
        "auth_configured": bool(load_auth(p.root)),
        "host": str(viewer.get("host", "127.0.0.1")),
        "port": int(viewer.get("port", 8787)),
        "tls_enabled": bool(viewer.get("tls_enabled", False)),
        "allow_lan": bool(viewer.get("allow_lan", False)),
        "gmail_api_enabled": bool(gmail.get("api_enabled", False)),
        "takeout_source_count": len(sources),
        "takeout_source_existing": sum(1 for value in sources if Path(str(value)).expanduser().is_dir()),
        "tasks": tasks[:8],
    }


def _email_body(path: Path) -> dict[str, str]:
    try:
        msg = email.message_from_bytes(path.read_bytes(), policy=policy.default)
        html_body = _message_part(msg, "text/html")
        if html_body:
            sanitized = _sanitize_email_html(html_body)
            preview = _html_to_text(html_body)
            return {"mode": "html", "content": sanitized, "preview": preview}
        text_body = _message_part(msg, "text/plain")
        if text_body:
            return {"mode": "text", "content": text_body}
        return {"mode": "text", "content": msg.get_content() if not msg.is_multipart() else ""}
    except Exception as exc:
        return {"mode": "text", "content": f"Could not read message body: {exc}"}


def _stored_email_body(row) -> dict[str, str]:
    html_path = row["body_html_path"]
    if html_path and Path(html_path).exists():
        raw_html = Path(html_path).read_text(encoding="utf-8", errors="replace")
        return {"mode": "html", "content": _sanitize_email_html(raw_html), "preview": _html_to_text(raw_html)}
    return {"mode": "text", "content": row["body_text"] or ""}


def _message_part(msg: EmailMessage, content_type: str) -> str:
    if msg.is_multipart():
        for part in msg.walk():
            if part.get_content_type() == content_type and not part.get_content_disposition():
                return str(part.get_content())
        return ""
    if msg.get_content_type() == content_type:
        return str(msg.get_content())
    return ""


def _clean_email_row(item: dict) -> dict:
    for key in ("subject", "sender", "recipients", "cc", "bcc", "snippet"):
        if item.get(key):
            item[key] = html.unescape(str(item[key]))
    return item


def _html_to_text(value: str) -> str:
    without_blocks = re.sub(r"(?is)<(script|style|iframe|object|embed|head)\b.*?</\1>", " ", value)
    text = re.sub(r"(?s)<[^>]+>", " ", without_blocks)
    text = html.unescape(text)
    return re.sub(r"\s+", " ", text).strip()


def _sanitize_email_html(value: str) -> str:
    import nh3

    cleaned = nh3.clean(value, tags={"a", "b", "blockquote", "br", "code", "div", "em", "i", "li", "ol", "p", "pre", "span", "strong", "table", "tbody", "td", "th", "thead", "tr", "u", "ul"}, attributes={"a": {"href", "title"}, "td": {"colspan", "rowspan"}, "th": {"colspan", "rowspan"}}, url_schemes={"http", "https", "mailto"})
    return f"<!doctype html><html><head><meta charset=\"utf-8\"><base target=\"_blank\"><style>body{{font:14px Arial,sans-serif;line-height:1.5;color:#202124;margin:18px}}</style></head><body>{cleaned}</body></html>"
