from __future__ import annotations

import os
import tempfile
from copy import deepcopy
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import yaml

from .utils import atomic_copy, atomic_write_text

DEFAULT_ROOT = Path(os.environ.get("LOCALVAULT_ROOT", r"E:\LocalVault"))
DEFAULT_DOWNLOADS = str(Path.home() / "Downloads")

DEFAULT_CONFIG: dict[str, Any] = {
    "vault_root": str(DEFAULT_ROOT),
    "viewer": {
        "host": "127.0.0.1",
        "port": 8787,
        "allow_lan": False,
        "page_size": 60,
        "tls_enabled": False,
        "tls_certfile": "",
        "tls_keyfile": "",
    },
    "gmail": {
        "api_enabled": False,
        "credentials_file": str(DEFAULT_ROOT / "config" / "google_oauth_client_secret.json"),
        "token_file": str(DEFAULT_ROOT / "config" / "gmail_token.json"),
        "modify_remote": False,
        "batch_size": 100,
    },
    "photos": {"takeout_enabled": True},
    "semantic_archive": {
        "index_dir": str(DEFAULT_ROOT / "index" / "semantic"),
        "text_index_enabled": False,
        "semantic_enabled": False,
        "embedding_executable": "",
        "embedding_model": "",
        "ocr_enabled": False,
        "ocr_executable": "",
        "transcription_enabled": False,
        "transcription_executable": "",
        "transcription_model": "",
    },
    "source_sync": {
        "enabled": True,
        "google_takeout_sources": [DEFAULT_DOWNLOADS],
    },
    "backup_topology": {"copies": []},
    "safety": {"minimum_free_gb": 20, "hash_algorithm": "sha256", "never_delete_sources": True},
    "disk_clone": {
        "enabled": False,
        "provider": "clonezilla_offline",
        "interval_days": 30,
        "schedule_time": "03:00",
        "window_start": "03:00",
        "window_end": "04:00",
        "countdown_seconds": 300,
        "active_time_threshold_percent": 70,
        "active_time_sample_seconds": 300,
        "prestart_recheck_seconds": 20,
        "require_unlocked_interactive_session": True,
        "keep_target_offline": True,
        "allow_automatic_retry_same_night": False,
        "allow_real_provider_execution": False,
        "real_execution_authorized": False,
        "offline_runtime_validation": "static_or_virtual_only",
        "offline_runtime_tree_binding": "signed_extraction_manifest_required",
        "offline_runtime_tool_execution": "disabled_static_inspection_only",
        "offline_return_channel": "temporary_directory_fixture_only",
        "official_publisher_trust": "pinned_clonezilla_drbl_only",
        "local_extraction_attestation": "required_separate_trust_root",
        "local_attestation_fingerprint": "",
        "local_attestation_public_keyring": "<PRIVATE_LOCAL_ATTESTOR_PUBLIC_KEYRING>",
        "artifact_cache": "<PRIVATE_CLONEZILLA_ARTIFACT_CACHE>",
        "extraction_staging": "<PRIVATE_CLONEZILLA_EXTRACTION_STAGING>",
        "local_signing": "unavailable_not_configured",
        "real_extraction": "disabled",
        "static_inspection": "only",
        "real_execution": "disabled",
        "protected_paths": [],
    },
    "automation": {
        "task_prefix": "LocalVault",
        "execution_time_limit_hours": 8,
        "tasks": {
            "daily_backup": {"enabled": True, "name": "Daily Backup", "command": "daily-backup", "frequency": "daily", "time": "02:00", "days": []},
            "weekly_takeout": {"enabled": True, "name": "Weekly Takeout Import", "command": "auto-takeout", "frequency": "weekly", "time": "03:00", "days": ["Sunday"]},
            "verify_weekly": {"enabled": True, "name": "Verify Weekly", "command": "verify", "frequency": "weekly", "time": "04:00", "days": ["Sunday"]},
            "restore_drill": {"enabled": False, "name": "Weekly Restore Drill", "command": "recovery-drill --sample-size 20 --max-bytes 1073741824 --frequency weekly", "frequency": "weekly", "time": "05:00", "days": ["Sunday"]},
            "disk_clone": {"enabled": False, "name": "Legacy Bootable Disk Clone", "command": "disk-clone-run", "frequency": "daily", "time": "03:00", "days": [], "start_when_available": False},
        },
    },
}


@dataclass(frozen=True)
class VaultPaths:
    root: Path
    inbox: Path
    google_takeout_inbox: Path
    manual_imports_inbox: Path
    gmail_messages: Path
    gmail_attachments: Path
    photos: Path
    videos: Path
    db: Path
    logs: Path
    config: Path
    reports: Path


def paths(root: Path = DEFAULT_ROOT) -> VaultPaths:
    root = Path(root)
    return VaultPaths(
        root=root,
        inbox=root / "inbox",
        google_takeout_inbox=root / "inbox" / "google_takeout",
        manual_imports_inbox=root / "inbox" / "manual_imports",
        gmail_messages=root / "vault" / "gmail" / "messages",
        gmail_attachments=root / "vault" / "gmail" / "attachments",
        photos=root / "vault" / "fotos" / "imagens",
        videos=root / "vault" / "fotos" / "videos",
        db=root / "db" / "localvault.sqlite",
        logs=root / "logs",
        config=root / "config",
        reports=root / "reports",
    )


def ensure_directories(root: Path = DEFAULT_ROOT) -> VaultPaths:
    p = paths(root)
    for value in p.__dict__.values():
        path = Path(value)
        if path.suffix:
            path.parent.mkdir(parents=True, exist_ok=True)
        else:
            path.mkdir(parents=True, exist_ok=True)
    return p


def default_config(root: Path = DEFAULT_ROOT) -> dict[str, Any]:
    config = deepcopy(DEFAULT_CONFIG)
    root = Path(root)
    config["vault_root"] = str(root)
    config["gmail"]["credentials_file"] = str(root / "config" / "google_oauth_client_secret.json")
    config["gmail"]["token_file"] = str(root / "config" / "gmail_token.json")
    config["semantic_archive"]["index_dir"] = str(root / "index" / "semantic")
    return config


def write_example_config(root: Path = DEFAULT_ROOT) -> Path:
    p = paths(root)
    p.config.mkdir(parents=True, exist_ok=True)
    example = p.config / "config.example.yaml"
    atomic_write_text(example, yaml.safe_dump(default_config(root), sort_keys=False), encoding="utf-8")
    return example


def ensure_config(root: Path = DEFAULT_ROOT) -> dict[str, Any]:
    p = ensure_directories(root)
    example = write_example_config(root)
    config_file = p.config / "config.yaml"
    if not config_file.exists():
        atomic_copy(example, config_file)
    return load_config(root)


def load_config(root: Path = DEFAULT_ROOT) -> dict[str, Any]:
    config_file = paths(root).config / "config.yaml"
    if not config_file.exists():
        return default_config(root)
    return _deep_merge(default_config(root), yaml.safe_load(config_file.read_text(encoding="utf-8")) or {})


def write_desktop_settings(root: Path, payload: Any) -> None:
    """Update the desktop's allowlisted settings without replacing unrelated configuration."""
    if (
        type(payload) is not dict
        or not {"viewer", "gmail", "source_sync", "automation"} <= set(payload)
        or set(payload) - {"viewer", "gmail", "source_sync", "automation", "semantic_archive"}
    ):
        raise ValueError("Invalid desktop settings.")

    viewer = payload["viewer"]
    gmail = payload["gmail"]
    source_sync = payload["source_sync"]
    automation = payload["automation"]
    semantic_archive = payload.get("semantic_archive")
    if type(viewer) is not dict or set(viewer) != {
        "host",
        "port",
        "tls_enabled",
        "allow_lan",
        "tls_certfile",
        "tls_keyfile",
    }:
        raise ValueError("Invalid desktop settings.")
    if type(gmail) is not dict or set(gmail) != {
        "api_enabled",
        "credentials_file",
        "token_file",
    }:
        raise ValueError("Invalid desktop settings.")
    if type(source_sync) is not dict or set(source_sync) != {"enabled", "google_takeout_sources"}:
        raise ValueError("Invalid desktop settings.")
    if type(automation) is not dict or set(automation) != {"tasks"}:
        raise ValueError("Invalid desktop settings.")
    if semantic_archive is not None and (
        type(semantic_archive) is not dict
        or set(semantic_archive) != {"text_index_enabled"}
        or type(semantic_archive["text_index_enabled"]) is not bool
    ):
        raise ValueError("Invalid desktop settings.")

    def text(value: Any, name: str, *, allow_empty: bool = False) -> str:
        if type(value) is not str or len(value) > 4096 or (
            not allow_empty and not value.strip()
        ):
            raise ValueError(f"Invalid {name}.")
        return value

    host = text(viewer["host"], "viewer host")
    port = viewer["port"]
    if type(port) is not int or not 1 <= port <= 65535:
        raise ValueError("Invalid viewer port.")
    for flag in (viewer["tls_enabled"], viewer["allow_lan"], gmail["api_enabled"], source_sync["enabled"]):
        if type(flag) is not bool:
            raise ValueError("Invalid desktop setting.")
    tls_certfile = text(viewer["tls_certfile"], "TLS certificate path", allow_empty=True)
    tls_keyfile = text(viewer["tls_keyfile"], "TLS key path", allow_empty=True)
    credentials_file = text(gmail["credentials_file"], "Gmail credentials path", allow_empty=True)
    token_file = text(gmail["token_file"], "Gmail token path", allow_empty=True)

    sources = source_sync["google_takeout_sources"]
    if type(sources) is not list or len(sources) > 20:
        raise ValueError("Invalid Takeout source list.")
    sources = [text(source, "Takeout source path") for source in sources]

    task_updates = automation["tasks"]
    if type(task_updates) is not list or len(task_updates) > 8:
        raise ValueError("Invalid scheduled task list.")
    checked_tasks: list[dict[str, Any]] = []
    seen_task_keys: set[str] = set()
    for task in task_updates:
        if type(task) is not dict or not {
            "key",
            "enabled",
            "name",
            "frequency",
            "time",
        } <= set(task):
            raise ValueError("Invalid scheduled task.")
        if set(task) - {"key", "enabled", "name", "frequency", "time", "days"}:
            raise ValueError("Invalid scheduled task.")
        key = text(task["key"], "scheduled task key")
        if key in seen_task_keys:
            raise ValueError("Duplicate scheduled task key.")
        seen_task_keys.add(key)
        if type(task["enabled"]) is not bool:
            raise ValueError("Invalid scheduled task state.")
        name = text(task["name"], "scheduled task name")
        frequency = task["frequency"]
        if type(frequency) is not str or frequency not in {"daily", "weekly"}:
            raise ValueError("Invalid scheduled task frequency.")
        time = task["time"]
        if (
            type(time) is not str
            or len(time) != 5
            or time[2] != ":"
            or not (
                time[:2].isdigit()
                and time[3:].isdigit()
                and 0 <= int(time[:2]) <= 23
                and 0 <= int(time[3:]) <= 59
            )
        ):
            raise ValueError("Invalid scheduled task time.")
        update: dict[str, Any] = {
            "key": key,
            "enabled": task["enabled"],
            "name": name,
            "frequency": frequency,
            "time": time,
        }
        if "days" in task:
            days = task["days"]
            if type(days) is not list or any(
                type(day) is not str
                or day not in {"Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"}
                for day in days
            ):
                raise ValueError("Invalid scheduled task days.")
            update["days"] = days
        checked_tasks.append(update)

    root = Path(root).expanduser().resolve(strict=True)
    if not root.is_dir():
        raise ValueError("Vault root is not a directory.")
    config_path = paths(root).config / "config.yaml"
    config_dir = config_path.parent
    if config_dir.is_symlink() or (config_dir.exists() and not config_dir.is_dir()):
        raise ValueError("Configuration folder is not a regular folder.")
    if config_path.is_symlink() or (config_path.exists() and not config_path.is_file()):
        raise ValueError("Configuration file is not a regular file.")

    if config_path.exists():
        try:
            config = yaml.safe_load(config_path.read_text(encoding="utf-8"))
        except (OSError, yaml.YAMLError) as exc:
            raise ValueError("Existing configuration cannot be read safely.") from exc
        if config is None:
            config = {}
        if type(config) is not dict:
            raise ValueError("Existing configuration cannot be edited safely.")
    else:
        config = {}
    editable_sections = ["viewer", "gmail", "source_sync", "automation"]
    if semantic_archive is not None:
        editable_sections.append("semantic_archive")
    for section in editable_sections:
        if section not in config:
            config[section] = {}
        elif type(config[section]) is not dict:
            raise ValueError("Existing configuration cannot be edited safely.")

    configured_sources = config["source_sync"].get(
        "google_takeout_sources", default_config(root)["source_sync"]["google_takeout_sources"]
    )
    if type(configured_sources) is not list:
        raise ValueError("Existing Takeout sources cannot be edited safely.")
    if len(configured_sources) > 20 and len(sources) != 20:
        raise ValueError("The extra Takeout sources must be preserved.")
    config["viewer"].update(
        host=host,
        port=port,
        tls_enabled=viewer["tls_enabled"],
        allow_lan=viewer["allow_lan"],
        tls_certfile=tls_certfile,
        tls_keyfile=tls_keyfile,
    )
    config["gmail"].update(
        api_enabled=gmail["api_enabled"],
        credentials_file=credentials_file,
        token_file=token_file,
    )
    config["source_sync"].update(enabled=source_sync["enabled"])
    config["source_sync"]["google_takeout_sources"] = (
        sources + configured_sources[20:] if len(configured_sources) > 20 else sources
    )
    if semantic_archive is not None:
        config["semantic_archive"]["text_index_enabled"] = semantic_archive["text_index_enabled"]
    if "tasks" not in config["automation"]:
        config["automation"]["tasks"] = deepcopy(DEFAULT_CONFIG["automation"]["tasks"])
    configured_tasks = config["automation"].get("tasks")
    if type(configured_tasks) is not dict:
        raise ValueError("Existing scheduled tasks cannot be edited safely.")
    for key, default_task in DEFAULT_CONFIG["automation"]["tasks"].items():
        configured_tasks.setdefault(key, deepcopy(default_task))
    for update in checked_tasks:
        configured = configured_tasks.get(update["key"])
        if type(configured) is not dict:
            raise ValueError("A scheduled task no longer exists.")
        for key in ("enabled", "name", "frequency", "time", "days"):
            if key in update:
                configured[key] = update[key]

    config_dir.mkdir(parents=True, exist_ok=True)
    rendered = yaml.safe_dump(config, sort_keys=False, allow_unicode=True)
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=".localvault_config_", suffix=".part", dir=config_dir
    )
    temporary_path = Path(temporary_name)
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as output:
            output.write(rendered)
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary_path, config_path)
    finally:
        temporary_path.unlink(missing_ok=True)


def _deep_merge(base: dict[str, Any], override: dict[str, Any]) -> dict[str, Any]:
    for key, value in override.items():
        if isinstance(value, dict) and isinstance(base.get(key), dict):
            base[key] = _deep_merge(base[key], value)
        else:
            base[key] = value
    return base
