from __future__ import annotations

import os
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


def _deep_merge(base: dict[str, Any], override: dict[str, Any]) -> dict[str, Any]:
    for key, value in override.items():
        if isinstance(value, dict) and isinstance(base.get(key), dict):
            base[key] = _deep_merge(base[key], value)
        else:
            base[key] = value
    return base
