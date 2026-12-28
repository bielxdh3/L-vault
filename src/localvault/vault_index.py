from __future__ import annotations

import os
import subprocess
from pathlib import Path
from typing import Any

from . import db
from .config import VaultPaths


def source_label(row: Any) -> str:
    source = str(row["source"] or "").lower()
    media_type = str(row["media_type"] or "").lower()
    path = str(row["path"] or "").lower()
    if "gmail" in source or media_type == "email" or "gmail" in path:
        return "E-mail"
    if "photo" in source or "photos" in source or media_type in {"photo", "video"}:
        return "Fotos"
    return "Arquivo"


def safe_vault_path(
    root: Path,
    value: str,
    *,
    require_vault: bool = False,
    allow_managed_inbox: bool = False,
) -> Path:
    root_absolute = os.path.abspath(os.fspath(root))
    requested_absolute = os.path.abspath(os.fspath(value))
    root_prefix = os.path.join(root_absolute, "")
    root_resolved = os.path.realpath(root_absolute)
    root_resolved_prefix = os.path.join(root_resolved, "")
    if not requested_absolute.startswith(root_prefix) and not requested_absolute.startswith(root_resolved_prefix):
        raise ValueError("Path is outside LocalVault.")
    if require_vault:
        vault_absolute = os.path.join(root_absolute, "vault")
        vault_resolved = os.path.realpath(vault_absolute)
        if (
            not requested_absolute.startswith(os.path.join(vault_absolute, ""))
            and not requested_absolute.startswith(os.path.join(vault_resolved, ""))
        ):
            raise ValueError("Path is outside the Vault storage folder.")
    elif allow_managed_inbox:
        vault_absolute = os.path.join(root_absolute, "vault")
        inbox_absolute = os.path.join(root_absolute, "inbox", "google_takeout")
        vault_resolved = os.path.realpath(vault_absolute)
        inbox_resolved = os.path.realpath(inbox_absolute)
        if (
            not requested_absolute.startswith(os.path.join(vault_absolute, ""))
            and not requested_absolute.startswith(os.path.join(inbox_absolute, ""))
            and not requested_absolute.startswith(os.path.join(vault_resolved, ""))
            and not requested_absolute.startswith(os.path.join(inbox_resolved, ""))
        ):
            raise ValueError("Path is outside managed LocalVault storage.")

    requested_resolved = os.path.realpath(requested_absolute)
    if not requested_resolved.startswith(os.path.join(root_resolved, "")):
        raise ValueError("Path is outside LocalVault.")
    if require_vault:
        vault_resolved = os.path.realpath(os.path.join(root_absolute, "vault"))
        if not requested_resolved.startswith(os.path.join(vault_resolved, "")):
            raise ValueError("Path is outside the Vault storage folder.")
    elif allow_managed_inbox:
        vault_resolved = os.path.realpath(os.path.join(root_absolute, "vault"))
        inbox_resolved = os.path.realpath(os.path.join(root_absolute, "inbox", "google_takeout"))
        if (
            not requested_resolved.startswith(os.path.join(vault_resolved, ""))
            and not requested_resolved.startswith(os.path.join(inbox_resolved, ""))
        ):
            raise ValueError("Path is outside managed LocalVault storage.")
    return Path(requested_resolved)


def open_in_explorer(root: Path, path: Path) -> None:
    path = safe_vault_path(root, str(path), require_vault=True)
    path_value = os.path.abspath(os.path.realpath(os.fspath(path)))
    vault_root = os.path.abspath(os.path.realpath(os.fspath(root / "vault")))
    vault_root_prefix = os.path.join(vault_root, "")
    if not path_value.startswith(vault_root_prefix):
        raise ValueError("Path is outside the Vault storage folder.")
    path_exists = os.path.exists(path_value)
    if os.name != "nt":
        return
    target_value = path_value if path_exists else os.path.dirname(path_value)
    target_value = os.path.abspath(os.path.realpath(target_value))
    if target_value != vault_root and not target_value.startswith(vault_root_prefix):
        raise ValueError("Path is outside the Vault storage folder.")
    if os.path.exists(path_value) and os.path.isfile(path_value):
        try:
            subprocess.Popen(["explorer.exe", f"/select,{path_value}"])
        except OSError:
            if os.path.exists(target_value):
                os.startfile(target_value)  # type: ignore[attr-defined]
    elif os.path.exists(target_value):
        os.startfile(target_value)  # type: ignore[attr-defined]


def dashboard_data(p: VaultPaths) -> dict[str, Any]:
    vault_root = p.root / "vault"
    with db.connect(p.db) as conn:
        gmail_rows = conn.execute("SELECT eml_path FROM gmail_messages").fetchall()
        attachment_rows = conn.execute("SELECT path FROM gmail_attachments").fetchall()
        photo_rows = conn.execute("SELECT path,media_type FROM photo_items").fetchall()
        file_rows = conn.execute("SELECT * FROM files ORDER BY first_seen_at DESC, id DESC LIMIT 25").fetchall()
        existing_files = conn.execute("SELECT path,size FROM files").fetchall()
        stats = {
            "emails": _existing_count((row["eml_path"] for row in gmail_rows), p.root),
            "email_indexed": len(gmail_rows),
            "attachments": _existing_count((row["path"] for row in attachment_rows), p.root),
            "photos": _existing_count((row["path"] for row in photo_rows if row["media_type"] == "photo"), p.root),
            "videos": _existing_count((row["path"] for row in photo_rows if row["media_type"] == "video"), p.root),
            "storage": sum(
                int(row["size"] or 0)
                for row in existing_files
                if (path := _index_path(p.root, row["path"])) is not None and path.exists()
            ),
            "missing_files": sum(
                1
                for row in existing_files
                if (path := _index_path(p.root, row["path"])) is not None and not path.exists()
            ),
            "last_run": conn.execute("SELECT * FROM backup_runs ORDER BY id DESC LIMIT 1").fetchone(),
        }
    recent = []
    for row in file_rows:
        path = _index_path(p.root, row["path"])
        if path is None or not path.is_relative_to(vault_root.resolve()):
            continue
        recent.append({
            "path": str(row["path"]),
            "name": path.name,
            "size": int(row["size"] or 0),
            "source": source_label(row),
            "media_type": row["media_type"] or "file",
            "exists": path.exists(),
            "first_seen_at": row["first_seen_at"],
        })
    return {"stats": stats, "recent_files": recent}


def cleanup_missing_index_entries(p: VaultPaths, *, preserve_photo_items: bool = False) -> int:
    removed = 0
    with db.connect(p.db) as conn:
        for row in conn.execute("SELECT id,path FROM files ORDER BY id").fetchall():
            value = str(row["path"] or "")
            path = _index_path(p.root, value)
            if path is None or path.exists():
                continue
            removed += _delete_index_for_path(conn, value, preserve_photo_item=preserve_photo_items)
        for row in conn.execute("SELECT id,eml_path FROM gmail_messages WHERE eml_path IS NOT NULL AND eml_path != ''").fetchall():
            path = _index_path(p.root, row["eml_path"])
            if path is not None and not path.exists():
                conn.execute("DELETE FROM gmail_messages WHERE id=?", (row["id"],))
                removed += 1
        for row in conn.execute("SELECT id,path FROM gmail_attachments WHERE path IS NOT NULL AND path != ''").fetchall():
            path = _index_path(p.root, row["path"])
            if path is not None and not path.exists():
                conn.execute("DELETE FROM gmail_attachments WHERE id=?", (row["id"],))
                removed += 1
        for row in conn.execute("SELECT id,path FROM photo_items WHERE path IS NOT NULL AND path != ''").fetchall():
            path = _index_path(p.root, row["path"])
            if path is not None and not path.exists():
                if preserve_photo_items:
                    conn.execute("UPDATE photo_items SET is_available=0 WHERE id=?", (row["id"],))
                else:
                    conn.execute("DELETE FROM photo_items WHERE id=?", (row["id"],))
                    removed += 1
    return removed


class PartialDeleteError(OSError):
    def __init__(self, remaining_paths: set[str]):
        self.remaining_paths = tuple(sorted(remaining_paths))
        super().__init__(
            "Deletion did not finish; these paths remain or could not be removed: "
            + ", ".join(self.remaining_paths)
        )


def delete_local_file_and_index(p: VaultPaths, path: Path) -> int:
    value = str(path)
    path = safe_vault_path(p.root, value, require_vault=True)
    path_value = os.path.abspath(os.path.realpath(os.fspath(path)))
    vault_root = os.path.abspath(os.path.realpath(os.fspath(p.root / "vault")))
    if not path_value.startswith(os.path.join(vault_root, "")):
        raise ValueError("Path is outside the Vault storage folder.")
    removed = 0
    remaining: set[str] = set()
    with db.connect(p.db) as conn:
        if not _path_is_indexed(conn, value):
            raise ValueError("Path does not match an exact path recorded in the index.")
        related_paths = {
            str(row["path"])
            for row in conn.execute(
                "SELECT path FROM gmail_attachments WHERE gmail_message_id IN "
                "(SELECT id FROM gmail_messages WHERE eml_path=?)",
                (value,),
            )
            if row["path"]
        }
        related_paths.update(
            str(row["body_html_path"])
            for row in conn.execute(
                "SELECT body_html_path FROM gmail_bodies WHERE gmail_message_id IN "
                "(SELECT id FROM gmail_messages WHERE eml_path=?)",
                (value,),
            )
            if row["body_html_path"]
        )
        for related in sorted(related_paths):
            try:
                related_path = safe_vault_path(p.root, related, require_vault=True)
            except (OSError, RuntimeError, TypeError, ValueError):
                remaining.add(related)
                continue
            related_value = os.path.abspath(os.path.realpath(os.fspath(related_path)))
            if related_value == path_value or _path_is_referenced_elsewhere(conn, related, value):
                continue
            if os.path.exists(related_value):
                if not os.path.isfile(related_value):
                    remaining.add(related)
                    continue
                try:
                    os.unlink(related_value)
                except OSError:
                    remaining.add(related)
                    continue
                removed += 1
            conn.execute(
                "UPDATE gmail_bodies SET body_html_path=NULL WHERE body_html_path=? "
                "AND gmail_message_id IN (SELECT id FROM gmail_messages WHERE eml_path=?)",
                (related, value),
            )
            removed += _delete_index_for_path(conn, related)
        if not remaining:
            if os.path.exists(path_value):
                if not os.path.isfile(path_value):
                    remaining.add(value)
                else:
                    try:
                        os.unlink(path_value)
                    except OSError:
                        remaining.add(value)
                    else:
                        removed += 1
        if not remaining:
            removed += conn.execute(
                "DELETE FROM gmail_bodies WHERE gmail_message_id IN "
                "(SELECT id FROM gmail_messages WHERE eml_path=?)",
                (value,),
            ).rowcount
            removed += conn.execute(
                "DELETE FROM gmail_attachments WHERE gmail_message_id IN "
                "(SELECT id FROM gmail_messages WHERE eml_path=?)",
                (value,),
            ).rowcount
            removed += _delete_index_for_path(conn, value)
    if remaining:
        raise PartialDeleteError(remaining)
    return removed


def _path_is_indexed(conn, path: str) -> bool:
    queries = (
        "SELECT 1 FROM files WHERE path=? LIMIT 1",
        "SELECT 1 FROM gmail_messages WHERE eml_path=? LIMIT 1",
        "SELECT 1 FROM gmail_attachments WHERE path=? LIMIT 1",
        "SELECT 1 FROM gmail_bodies WHERE body_html_path=? LIMIT 1",
        "SELECT 1 FROM photo_items WHERE path=? LIMIT 1",
    )
    return any(conn.execute(query, (path,)).fetchone() for query in queries)


def _path_is_referenced_elsewhere(conn, path: str, deleting_message_path: str) -> bool:
    return bool(
        conn.execute(
            "SELECT 1 FROM gmail_attachments a WHERE a.path=? AND NOT EXISTS "
            "(SELECT 1 FROM gmail_messages m WHERE m.id=a.gmail_message_id AND m.eml_path=?) LIMIT 1",
            (path, deleting_message_path),
        ).fetchone()
        or conn.execute(
            "SELECT 1 FROM gmail_bodies b WHERE b.body_html_path=? AND NOT EXISTS "
            "(SELECT 1 FROM gmail_messages m WHERE m.id=b.gmail_message_id AND m.eml_path=?) LIMIT 1",
            (path, deleting_message_path),
        ).fetchone()
        or conn.execute(
            "SELECT 1 FROM gmail_messages WHERE eml_path=? AND eml_path<>? LIMIT 1",
            (path, deleting_message_path),
        ).fetchone()
        or conn.execute(
            "SELECT 1 FROM photo_items WHERE path=? OR sidecar_path=? OR original_path=? LIMIT 1",
            (path, path, path),
        ).fetchone()
    )


def _delete_index_for_path(conn, path: str, *, preserve_photo_item: bool = False) -> int:
    removed = 0
    removed += conn.execute("DELETE FROM files WHERE path=?", (path,)).rowcount
    removed += conn.execute("DELETE FROM gmail_attachments WHERE path=?", (path,)).rowcount
    if not preserve_photo_item:
        removed += conn.execute("DELETE FROM photo_items WHERE path=?", (path,)).rowcount
    removed += conn.execute("DELETE FROM gmail_messages WHERE eml_path=?", (path,)).rowcount
    return removed


def _existing_count(paths, root: Path) -> int:
    return sum(
        1
        for value in paths
        if (path := _index_path(root, value)) is not None and path.exists()
    )


def _index_path(root: Path, value: str | None) -> Path | None:
    if not value:
        return None
    try:
        return safe_vault_path(root, str(value), allow_managed_inbox=True)
    except (OSError, RuntimeError, TypeError, ValueError):
        return None


def _is_under(path: Path, root: Path) -> bool:
    try:
        resolved = path.resolve()
        root_resolved = root.resolve()
        return resolved == root_resolved or root_resolved in resolved.parents
    except Exception:
        return False
