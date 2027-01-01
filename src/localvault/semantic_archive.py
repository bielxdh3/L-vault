"""A rebuildable, local-only search cache for caller-supplied text chunks.

Always pass a dedicated derived-index path; this module has no vault-catalog
default and never reads source files or calls an embedding provider.
"""

from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass
import hashlib
import json
import math
import os
from pathlib import Path
import re
import sqlite3
import stat
from typing import Iterable, Iterator, Mapping, Sequence


_APPLICATION_ID = 0x4C564958
_SCHEMA_VERSION = 2
_MAX_TOP_K = 50
_MAX_VECTOR_DIMENSION = 4096
_MAX_SOURCE_REF = 1024
_MAX_CHUNK_ID = 256
_MAX_TEXT_CHARS = 100_000
_MAX_METADATA_BYTES = 8192
_REBUILD_BATCH_SIZE = 64
_EMPTY_REBUILD_DIGEST = hashlib.sha256(b"").hexdigest()
_TOKEN = re.compile(r"\w+", re.UNICODE)
_SQLITE_SIDECARS = ("-journal", "-wal", "-shm")


@dataclass(frozen=True, slots=True)
class ArchiveChunk:
    source_ref: str
    chunk_id: str
    text: str
    metadata: Mapping[str, object] | None = None
    embedding: Sequence[float] | None = None


@dataclass(frozen=True, slots=True)
class SearchResult:
    source_ref: str
    chunk_id: str
    text: str
    metadata: dict[str, object]
    score: float
    lexical_score: float | None
    vector_score: float | None
    evidence: str


def _sidecar_paths(index_path: Path) -> tuple[Path, ...]:
    return tuple(Path(f"{index_path}{suffix}") for suffix in _SQLITE_SIDECARS)


def _secure_posix_file(path: Path, *, create: bool = False) -> None:
    try:
        original = path.lstat()
    except FileNotFoundError:
        if not create:
            raise PermissionError("semantic index storage file is missing")
        try:
            descriptor = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        except FileExistsError as exc:
            raise PermissionError("semantic index storage path changed during creation") from exc
        try:
            os.fchmod(descriptor, 0o600)
            info = os.fstat(descriptor)
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_nlink != 1:
                raise PermissionError("semantic index storage file is not privately owned")
            if stat.S_IMODE(info.st_mode) != 0o600:
                raise PermissionError("semantic index storage file permissions are not private")
        finally:
            os.close(descriptor)
        return

    if not stat.S_ISREG(original.st_mode) or original.st_uid != os.geteuid() or original.st_nlink != 1:
        raise PermissionError("semantic index storage path is not a private regular file")
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    try:
        descriptor = os.open(path, flags)
    except OSError as exc:
        raise PermissionError("semantic index storage file could not be verified") from exc
    try:
        info = os.fstat(descriptor)
        if not os.path.samestat(original, info) or not stat.S_ISREG(info.st_mode):
            raise PermissionError("semantic index storage path changed during verification")
        if info.st_uid != os.geteuid() or info.st_nlink != 1:
            raise PermissionError("semantic index storage file is not privately owned")
        os.fchmod(descriptor, 0o600)
        info = os.fstat(descriptor)
        if stat.S_IMODE(info.st_mode) != 0o600:
            raise PermissionError("semantic index storage file permissions are not private")
    finally:
        os.close(descriptor)


def _verify_posix_storage(index_path: Path, *, create: bool) -> None:
    try:
        directory = index_path.parent.lstat()
    except OSError as exc:
        raise PermissionError("semantic index parent directory could not be verified") from exc
    if not stat.S_ISDIR(directory.st_mode) or directory.st_uid != os.geteuid():
        raise PermissionError("semantic index parent directory is not privately owned")
    mode = stat.S_IMODE(directory.st_mode)
    if mode & 0o077 or mode & 0o700 != 0o700:
        raise PermissionError("semantic index parent directory permissions are not private")

    _secure_posix_file(index_path, create=create)
    for sidecar in _sidecar_paths(index_path):
        if sidecar.exists() or sidecar.is_symlink():
            _secure_posix_file(sidecar)


def _query_windows_acl_facts(paths: list[Path]) -> list[dict[str, object]]:
    """Read the fixed storage paths and their ancestry through bounded Win32 calls."""
    import ctypes
    import ntpath
    from ctypes import wintypes
    from pathlib import PureWindowsPath

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    advapi = ctypes.WinDLL("advapi32", use_last_error=True)
    handle_type = wintypes.HANDLE
    dword = wintypes.DWORD
    pointer = ctypes.c_void_p

    kernel.GetCurrentProcess.restype = handle_type
    kernel.CreateFileW.argtypes = [wintypes.LPCWSTR, dword, dword, pointer, dword, dword, handle_type]
    kernel.CreateFileW.restype = handle_type
    kernel.GetFileInformationByHandleEx.argtypes = [handle_type, ctypes.c_int, pointer, dword]
    kernel.GetFileInformationByHandleEx.restype = wintypes.BOOL
    kernel.CloseHandle.argtypes = [handle_type]
    kernel.CloseHandle.restype = wintypes.BOOL
    kernel.LocalFree.argtypes = [pointer]
    kernel.LocalFree.restype = pointer
    advapi.OpenProcessToken.argtypes = [handle_type, dword, ctypes.POINTER(handle_type)]
    advapi.OpenProcessToken.restype = wintypes.BOOL
    advapi.GetTokenInformation.argtypes = [handle_type, ctypes.c_int, pointer, dword, ctypes.POINTER(dword)]
    advapi.GetTokenInformation.restype = wintypes.BOOL
    advapi.GetSecurityInfo.argtypes = [
        handle_type, ctypes.c_int, dword, ctypes.POINTER(pointer), ctypes.POINTER(pointer),
        ctypes.POINTER(pointer), ctypes.POINTER(pointer), ctypes.POINTER(pointer),
    ]
    advapi.GetSecurityInfo.restype = dword
    advapi.GetSecurityDescriptorOwner.argtypes = [pointer, ctypes.POINTER(pointer), ctypes.POINTER(wintypes.BOOL)]
    advapi.GetSecurityDescriptorOwner.restype = wintypes.BOOL
    advapi.GetSecurityDescriptorDacl.argtypes = [
        pointer, ctypes.POINTER(wintypes.BOOL), ctypes.POINTER(pointer), ctypes.POINTER(wintypes.BOOL),
    ]
    advapi.GetSecurityDescriptorDacl.restype = wintypes.BOOL
    advapi.GetSecurityDescriptorControl.argtypes = [pointer, ctypes.POINTER(wintypes.WORD), ctypes.POINTER(wintypes.DWORD)]
    advapi.GetSecurityDescriptorControl.restype = wintypes.BOOL
    advapi.GetAclInformation.argtypes = [pointer, pointer, dword, ctypes.c_int]
    advapi.GetAclInformation.restype = wintypes.BOOL
    advapi.GetAce.argtypes = [pointer, dword, ctypes.POINTER(pointer)]
    advapi.GetAce.restype = wintypes.BOOL
    advapi.IsValidSid.argtypes = [pointer]
    advapi.IsValidSid.restype = wintypes.BOOL
    advapi.ConvertSidToStringSidW.argtypes = [pointer, ctypes.POINTER(wintypes.LPWSTR)]
    advapi.ConvertSidToStringSidW.restype = wintypes.BOOL

    class TokenUser(ctypes.Structure):
        _fields_ = [("sid", pointer), ("attributes", dword)]

    class TokenOwner(ctypes.Structure):
        _fields_ = [("owner", pointer)]

    class FileAttributeTagInfo(ctypes.Structure):
        _fields_ = [("attributes", dword), ("reparse_tag", dword)]

    class AclSizeInformation(ctypes.Structure):
        _fields_ = [("ace_count", dword), ("bytes_in_use", dword), ("bytes_free", dword)]

    class AceHeader(ctypes.Structure):
        _fields_ = [("ace_type", wintypes.BYTE), ("ace_flags", wintypes.BYTE), ("ace_size", wintypes.WORD)]

    def win_error(message: str, code: int | None = None) -> OSError:
        return OSError(code if code is not None else ctypes.get_last_error(), message)

    def sid_string(sid: pointer) -> str:
        if not sid or not advapi.IsValidSid(sid):
            raise win_error("Windows returned an invalid ACL SID")
        value = wintypes.LPWSTR()
        if not advapi.ConvertSidToStringSidW(sid, ctypes.byref(value)):
            raise win_error("Windows ACL SID could not be converted")
        try:
            return value.value
        finally:
            kernel.LocalFree(ctypes.cast(value, pointer))

    token = handle_type()
    if not advapi.OpenProcessToken(kernel.GetCurrentProcess(), 0x0008, ctypes.byref(token)):
        raise win_error("current Windows user could not be identified")
    try:
        def token_sid(info_class, value_type, field):
            needed = dword()
            advapi.GetTokenInformation(token, info_class, None, 0, ctypes.byref(needed))
            if not needed.value:
                raise win_error("current Windows token identity could not be identified")
            token_buffer = ctypes.create_string_buffer(needed.value)
            if not advapi.GetTokenInformation(token, info_class, token_buffer, needed, ctypes.byref(needed)):
                raise win_error("current Windows token identity could not be identified")
            value = getattr(ctypes.cast(token_buffer, ctypes.POINTER(value_type)).contents, field)
            return sid_string(value)

        caller_sid = token_sid(1, TokenUser, "sid")
        expected_owner_sid = token_sid(4, TokenOwner, "owner")
    finally:
        kernel.CloseHandle(token)

    targets: dict[str, Path] = {}
    chains: dict[str, tuple[str, ...]] = {}
    for path in paths:
        full_path = ntpath.abspath(os.fspath(path))
        key = ntpath.normcase(ntpath.normpath(full_path))
        parts = PureWindowsPath(full_path).parts
        if not parts:
            raise win_error("semantic index path is invalid")
        current = PureWindowsPath(parts[0])
        chain = [str(current)]
        for part in parts[1:]:
            current /= part
            chain.append(str(current))
        targets[key] = path
        chains[key] = tuple(chain)

    component_facts: dict[str, dict[str, object]] = {}
    target_keys = set(targets)
    for target_key, chain in chains.items():
        for component in chain:
            component_key = ntpath.normcase(ntpath.normpath(component))
            if component_key in component_facts:
                fact = component_facts[component_key]
            else:
                access = 0x80 | (0x00020000 if component_key in target_keys else 0)  # FILE_READ_ATTRIBUTES | READ_CONTROL
                extended = component
                if not extended.startswith("\\\\?\\"):
                    if extended.startswith("\\\\"):
                        extended = "\\\\?\\UNC\\" + extended[2:]
                    else:
                        extended = "\\\\?\\" + extended
                handle = kernel.CreateFileW(extended, access, 0x7, None, 3, 0x02200000, None)
                if handle == ctypes.c_void_p(-1).value:
                    error = ctypes.get_last_error()
                    if error in (2, 3):
                        fact = {"exists": False}
                    else:
                        raise win_error("semantic index storage path could not be opened", error)
                else:
                    try:
                        tag = FileAttributeTagInfo()
                        if not kernel.GetFileInformationByHandleEx(handle, 9, ctypes.byref(tag), ctypes.sizeof(tag)):
                            raise win_error("semantic index storage attributes could not be read")
                        fact = {"exists": True, "reparse": bool(tag.attributes & 0x400)}  # FILE_ATTRIBUTE_REPARSE_POINT
                        if component_key in target_keys and not fact["reparse"]:
                            owner = pointer()
                            dacl = pointer()
                            descriptor = pointer()
                            status = advapi.GetSecurityInfo(
                                handle, 1, 0x00000005, ctypes.byref(owner), None, ctypes.byref(dacl), None,
                                ctypes.byref(descriptor),
                            )  # SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION
                            if status:
                                raise win_error("semantic index Windows ACL could not be read", status)
                            try:
                                owner_sid = sid_string(owner)
                                present = wintypes.BOOL()
                                descriptor_dacl = pointer()
                                defaulted = wintypes.BOOL()
                                control = wintypes.WORD()
                                revision = dword()
                                if not advapi.GetSecurityDescriptorDacl(
                                    descriptor, ctypes.byref(present), ctypes.byref(descriptor_dacl), ctypes.byref(defaulted)
                                ) or not advapi.GetSecurityDescriptorControl(descriptor, ctypes.byref(control), ctypes.byref(revision)):
                                    raise win_error("semantic index Windows ACL control could not be read")
                                rules: list[dict[str, object]] = []
                                if present.value and descriptor_dacl:
                                    size = AclSizeInformation()
                                    if not advapi.GetAclInformation(
                                        descriptor_dacl, ctypes.byref(size), ctypes.sizeof(size), 2
                                    ):
                                        raise win_error("semantic index Windows ACL entries could not be read")
                                    for index in range(size.ace_count):
                                        ace = pointer()
                                        if not advapi.GetAce(descriptor_dacl, index, ctypes.byref(ace)):
                                            raise win_error("semantic index Windows ACL entry could not be read")
                                        header = ctypes.cast(ace, ctypes.POINTER(AceHeader)).contents
                                        if header.ace_type in (1, 6, 10, 12):
                                            rules.append({"allow": False})
                                            continue
                                        if header.ace_type not in (0, 5, 9, 11):
                                            raise win_error("semantic index Windows ACL contains an unsupported entry")
                                        raw_ace = ctypes.string_at(ace, header.ace_size)
                                        sid_offset = 8
                                        if header.ace_type in (5, 11):
                                            if len(raw_ace) < 12:
                                                raise win_error("semantic index Windows ACL entry is incomplete")
                                            object_flags = int.from_bytes(raw_ace[8:12], "little")
                                            sid_offset += 4 + (16 if object_flags & 1 else 0) + (16 if object_flags & 2 else 0)
                                        sid = ctypes.cast(ace.value + sid_offset, pointer)
                                        inheritance = []
                                        if header.ace_flags & 0x01:
                                            inheritance.append("ObjectInherit")
                                        if header.ace_flags & 0x02:
                                            inheritance.append("ContainerInherit")
                                        propagation = "InheritOnly" if header.ace_flags & 0x08 else ""
                                        rules.append({
                                            "sid": sid_string(sid),
                                            "allow": True,
                                            "inheritance": " ".join(inheritance),
                                            "propagation": propagation,
                                        })
                                fact.update({
                                    "caller_sid": caller_sid,
                                    "owner_sid": owner_sid,
                                    "is_directory": bool(tag.attributes & 0x10),
                                    "protected": bool(control.value & 0x1000),
                                    "rules": rules,
                                })
                            finally:
                                kernel.LocalFree(descriptor)
                    finally:
                        kernel.CloseHandle(handle)
                component_facts[component_key] = fact
            if fact.get("reparse") is True or fact.get("exists") is not True:
                break

    rows: list[dict[str, object]] = []
    for key, path in targets.items():
        chain = chains[key]
        fact = None
        for component in chain:
            candidate = component_facts.get(ntpath.normcase(ntpath.normpath(component)), {})
            if candidate.get("reparse") is True:
                fact = {"exists": True, "reparse": True}
                break
            if candidate.get("exists") is not True:
                fact = {"exists": False}
                break
            fact = candidate
        rows.append({"path": str(path), "caller_sid": caller_sid, "expected_owner_sid": expected_owner_sid, **(fact or {})})
    return rows


def _verify_windows_storage(index_path: Path, *, create: bool) -> None:
    """Use one bounded snapshot; accept only TokenUser or its confirmed TokenOwner as owner."""
    from .clone_runtime_security import (
        ADMINISTRATORS_SID,
        CREATOR_OWNER_SID,
        OWNER_RIGHTS_SID,
        SYSTEM_SID,
        _is_inherit_only,
    )

    paths = (index_path.parent, index_path, *_sidecar_paths(index_path))

    def verify_rows(rows: list[dict[str, object]], *, allow_missing_index: bool) -> None:
        if len(rows) != len(paths):
            raise PermissionError("semantic index Windows ACL evidence is incomplete")
        caller_sid = str(rows[0].get("caller_sid", ""))
        expected_owner_sid = str(rows[0].get("expected_owner_sid", ""))
        if not caller_sid or not expected_owner_sid:
            raise PermissionError("semantic index Windows ACL owner could not be identified")
        allowed = {caller_sid, SYSTEM_SID, ADMINISTRATORS_SID, OWNER_RIGHTS_SID}
        if expected_owner_sid not in allowed:
            raise PermissionError("semantic index Windows token owner is not an allowed principal")
        expected_owners = {caller_sid, expected_owner_sid}
        for offset, row in enumerate(rows):
            if row.get("caller_sid") != caller_sid or row.get("expected_owner_sid") != expected_owner_sid:
                raise PermissionError("semantic index Windows token identity could not be verified")
            exists = row.get("exists") is True
            if not exists:
                if offset == 1 and not allow_missing_index:
                    raise PermissionError("semantic index file is missing")
                continue
            if row.get("reparse") is True:
                raise PermissionError("semantic index storage path contains a reparse point")
            if row.get("is_directory") is not (offset == 0):
                raise PermissionError("semantic index storage path has an unexpected file type")
            if offset == 0 and row.get("protected") is not True:
                raise PermissionError("semantic index parent ACL inherits unverified permissions")
            if row.get("owner_sid") not in expected_owners:
                raise PermissionError("semantic index storage path is not owned by the current user or token owner")
            rules = row.get("rules")
            if not isinstance(rules, list) or not rules:
                raise PermissionError("semantic index Windows ACL could not be read")
            current_user_access = False
            current_user_file_inheritance = False
            for rule in rules:
                if not isinstance(rule, dict):
                    raise PermissionError("semantic index Windows ACL entry could not be read")
                if not rule.get("allow"):
                    continue
                sid = str(rule.get("sid", ""))
                if sid == caller_sid:
                    current_user_access = True
                    if offset == 0 and "objectinherit" in str(rule.get("inheritance", "")).casefold():
                        current_user_file_inheritance = True
                if sid in allowed:
                    continue
                if offset == 0 and sid == CREATOR_OWNER_SID and _is_inherit_only(rule):
                    continue
                raise PermissionError("semantic index storage ACL is not private; another principal has access")
            if not current_user_access:
                raise PermissionError("semantic index current-user ACL access could not be verified")
            if offset == 0 and not current_user_file_inheritance:
                raise PermissionError("semantic index parent ACL file inheritance could not be verified")

    try:
        rows = _query_windows_acl_facts(list(paths))
        verify_rows(rows, allow_missing_index=create)
        if rows[1].get("exists") is not True:
            descriptor = os.open(index_path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
            os.close(descriptor)
            rows = _query_windows_acl_facts(list(paths))
            verify_rows(rows, allow_missing_index=False)
    except PermissionError:
        raise
    except Exception as exc:
        raise PermissionError("semantic index Windows ACL could not be verified") from exc


def _verify_private_storage(index_path: Path, *, create: bool = False) -> None:
    if os.name == "posix":
        _verify_posix_storage(index_path, create=create)
    elif os.name == "nt":
        _verify_windows_storage(index_path, create=create)
    else:
        raise PermissionError("semantic index private storage is unsupported on this platform")


def is_corrupt_archive_error(error: BaseException) -> bool:
    """Whether an archive failure means a corrupt or incompatible derived index."""
    return isinstance(error, ValueError) or (
        isinstance(error, sqlite3.DatabaseError)
        and not isinstance(error, sqlite3.OperationalError)
    )


def discard_corrupt_archive(index_path: str | os.PathLike[str]) -> None:
    """Remove a verified private derived archive and its SQLite sidecars."""
    path = Path(index_path)
    _verify_private_storage(path, create=False)
    for candidate in (path, *_sidecar_paths(path)):
        try:
            candidate.unlink()
        except FileNotFoundError:
            continue


class SemanticArchive:
    """Store derived chunks in an explicitly supplied, privately permissioned SQLite file."""

    def __init__(self, index_path: str | os.PathLike[str]):
        raw_path = os.fspath(index_path)
        if not raw_path or raw_path == ":memory:":
            raise ValueError("a dedicated index-file path is required")
        self._index_path = Path(raw_path)
        _verify_private_storage(self._index_path, create=True)
        self._initialize()

    @contextmanager
    def _connection(self) -> Iterator[sqlite3.Connection]:
        _verify_private_storage(self._index_path)
        conn = sqlite3.connect(self._index_path, timeout=5.0)
        conn.row_factory = sqlite3.Row
        try:
            yield conn
            conn.commit()
        except BaseException:
            conn.rollback()
            raise
        finally:
            conn.close()

    @staticmethod
    def _create_rebuild_tables(conn: sqlite3.Connection) -> None:
        conn.execute(
            "CREATE TABLE rebuild_chunks ("
            "source_ref TEXT NOT NULL, chunk_id TEXT NOT NULL, text TEXT NOT NULL, "
            "metadata TEXT NOT NULL, embedding TEXT, "
            "PRIMARY KEY (source_ref, chunk_id))"
        )
        conn.execute("CREATE TABLE rebuild_state (key TEXT PRIMARY KEY, value TEXT NOT NULL)")

    def _initialize(self) -> None:
        with self._connection() as conn:
            app_id = conn.execute("PRAGMA application_id").fetchone()[0]
            version = conn.execute("PRAGMA user_version").fetchone()[0]
            tables = {
                row[0]
                for row in conn.execute(
                    "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'"
                )
            }
            if app_id == 0 and version == 0 and not tables:
                conn.execute(f"PRAGMA application_id = {_APPLICATION_ID}")
                conn.execute(
                    "CREATE TABLE chunks ("
                    "source_ref TEXT NOT NULL, chunk_id TEXT NOT NULL, text TEXT NOT NULL, "
                    "metadata TEXT NOT NULL, embedding TEXT, "
                    "PRIMARY KEY (source_ref, chunk_id))"
                )
                conn.execute(
                    "CREATE TABLE archive_state (key TEXT PRIMARY KEY, value TEXT NOT NULL)"
                )
                self._create_rebuild_tables(conn)
                conn.execute(f"PRAGMA user_version = {_SCHEMA_VERSION}")
            elif app_id != _APPLICATION_ID:
                raise ValueError("index path is not an initialized semantic archive")
            elif version == 1 and tables == {"chunks", "archive_state"}:
                self._create_rebuild_tables(conn)
                conn.execute(f"PRAGMA user_version = {_SCHEMA_VERSION}")
            elif version != _SCHEMA_VERSION or tables != {
                "chunks", "archive_state", "rebuild_chunks", "rebuild_state"
            }:
                raise ValueError("semantic archive schema is incomplete or unexpected")

    @staticmethod
    def _validate_ref(value: str, name: str, limit: int) -> str:
        if not isinstance(value, str) or not value or len(value) > limit or "\x00" in value:
            raise ValueError(f"{name} must be a non-empty string of at most {limit} characters")
        return value

    @classmethod
    def _validate_vector(cls, value: Sequence[float] | None) -> tuple[float, ...] | None:
        if value is None:
            return None
        if isinstance(value, (str, bytes, bytearray)) or not isinstance(value, Sequence) or not value:
            raise ValueError("embedding must be a non-empty sequence of finite numbers")
        if len(value) > _MAX_VECTOR_DIMENSION:
            raise ValueError("embedding dimension exceeds the supported maximum")
        vector: list[float] = []
        for item in value:
            if isinstance(item, bool) or not isinstance(item, (int, float)):
                raise ValueError("embedding values must be finite numbers")
            try:
                number = float(item)
            except OverflowError as exc:
                raise ValueError("embedding values must be finite numbers") from exc
            if not math.isfinite(number):
                raise ValueError("embedding values must be finite numbers")
            vector.append(number)
        if not any(vector):
            raise ValueError("embedding must have a non-zero norm")
        return tuple(vector)

    @staticmethod
    def _validate_metadata(value: Mapping[str, object] | None) -> tuple[dict[str, object], str]:
        if value is None:
            result: dict[str, object] = {}
        elif isinstance(value, Mapping) and len(value) <= 64:
            result = {}
            for key, item in value.items():
                if not isinstance(key, str) or not key or len(key) > 64 or "\x00" in key:
                    raise ValueError("metadata keys must be short non-empty strings")
                if isinstance(item, bool) or item is None or isinstance(item, str) or isinstance(item, int):
                    if isinstance(item, str) and len(item) > 512:
                        raise ValueError("metadata string values are limited to 512 characters")
                elif isinstance(item, float) and math.isfinite(item):
                    pass
                else:
                    raise ValueError("metadata values must be finite JSON scalar values")
                result[key] = item
        else:
            raise ValueError("metadata must be a mapping with at most 64 entries")
        encoded = json.dumps(result, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False)
        if len(encoded.encode("utf-8")) > _MAX_METADATA_BYTES:
            raise ValueError("encoded metadata exceeds the supported size")
        return result, encoded

    @classmethod
    def _validated_chunk(cls, chunk: ArchiveChunk) -> tuple[str, str, str, str, tuple[float, ...] | None]:
        if not isinstance(chunk, ArchiveChunk):
            raise TypeError("chunks must be ArchiveChunk values")
        source_ref = cls._validate_ref(chunk.source_ref, "source_ref", _MAX_SOURCE_REF)
        chunk_id = cls._validate_ref(chunk.chunk_id, "chunk_id", _MAX_CHUNK_ID)
        if not isinstance(chunk.text, str) or len(chunk.text) > _MAX_TEXT_CHARS:
            raise ValueError(f"text must be a string of at most {_MAX_TEXT_CHARS} characters")
        _, metadata_json = cls._validate_metadata(chunk.metadata)
        vector = cls._validate_vector(chunk.embedding)
        return source_ref, chunk_id, chunk.text, metadata_json, vector

    @staticmethod
    def _dimension(conn: sqlite3.Connection, *, staging: bool = False) -> int | None:
        state_table = "rebuild_state" if staging else "archive_state"
        row = conn.execute(f"SELECT value FROM {state_table} WHERE key = 'vector_dimension'").fetchone()
        if row is None:
            return None
        try:
            value = int(row[0])
        except (TypeError, ValueError) as exc:
            raise ValueError("stored vector dimension is malformed") from exc
        if value < 1 or value > _MAX_VECTOR_DIMENSION:
            raise ValueError("stored vector dimension is malformed")
        return value

    @classmethod
    def _store_chunk(
        cls,
        conn: sqlite3.Connection,
        row: tuple[str, str, str, str, tuple[float, ...] | None],
        *,
        staging: bool = False,
    ) -> None:
        source_ref, chunk_id, text, metadata_json, vector = row
        chunks_table = "rebuild_chunks" if staging else "chunks"
        state_table = "rebuild_state" if staging else "archive_state"
        dimension = cls._dimension(conn, staging=staging)
        replacing_vector = vector is None and dimension is not None and conn.execute(
            f"SELECT 1 FROM {chunks_table} WHERE source_ref = ? AND chunk_id = ? AND embedding IS NOT NULL",
            (source_ref, chunk_id),
        ).fetchone() is not None
        if vector is not None:
            if dimension is not None and dimension != len(vector):
                raise ValueError("embedding dimension does not match this index")
            if dimension is None:
                conn.execute(
                    f"INSERT INTO {state_table} (key, value) VALUES ('vector_dimension', ?)",
                    (str(len(vector)),),
                )
        conn.execute(
            f"INSERT INTO {chunks_table} (source_ref, chunk_id, text, metadata, embedding) VALUES (?, ?, ?, ?, ?) "
            "ON CONFLICT (source_ref, chunk_id) DO UPDATE SET "
            "text=excluded.text, metadata=excluded.metadata, embedding=excluded.embedding",
            (source_ref, chunk_id, text, metadata_json,
             json.dumps(vector, separators=(",", ":"), allow_nan=False) if vector is not None else None),
        )
        if replacing_vector:
            cls._clear_unused_dimension(conn, staging=staging)

    @staticmethod
    def _clear_unused_dimension(conn: sqlite3.Connection, *, staging: bool = False) -> None:
        chunks_table = "rebuild_chunks" if staging else "chunks"
        state_table = "rebuild_state" if staging else "archive_state"
        if conn.execute(f"SELECT 1 FROM {chunks_table} WHERE embedding IS NOT NULL LIMIT 1").fetchone() is None:
            conn.execute(f"DELETE FROM {state_table} WHERE key = 'vector_dimension'")

    @staticmethod
    def _rebuild_checkpoint(conn: sqlite3.Connection) -> tuple[int, str, bool]:
        state = dict(conn.execute("SELECT key, value FROM rebuild_state"))
        if not state:
            return 0, _EMPTY_REBUILD_DIGEST, False
        if set(state) - {"processed_count", "prefix_digest", "vector_dimension"}:
            raise ValueError("semantic rebuild checkpoint is malformed")
        if "processed_count" not in state or "prefix_digest" not in state:
            raise ValueError("semantic rebuild checkpoint is malformed")
        try:
            processed_count = int(state["processed_count"])
        except (TypeError, ValueError) as exc:
            raise ValueError("semantic rebuild checkpoint is malformed") from exc
        prefix_digest = state["prefix_digest"]
        if processed_count < 0 or not re.fullmatch(r"[0-9a-f]{64}", prefix_digest):
            raise ValueError("semantic rebuild checkpoint is malformed")
        return processed_count, prefix_digest, True

    @staticmethod
    def _fingerprint_row(
        digest: str,
        row: tuple[str, str, str, str, tuple[float, ...] | None],
    ) -> str:
        payload = json.dumps(row, separators=(",", ":"), allow_nan=False).encode("utf-8")
        previous = bytes.fromhex(digest)
        return hashlib.sha256(previous + len(payload).to_bytes(8, "big") + payload).hexdigest()

    @staticmethod
    def _clear_rebuild_state(conn: sqlite3.Connection) -> None:
        conn.execute("DELETE FROM rebuild_state")

    def _clear_stale_rebuild_chunks(self) -> None:
        while True:
            with self._connection() as conn:
                conn.execute("BEGIN IMMEDIATE")
                if self._rebuild_checkpoint(conn)[2]:
                    return
                deleted = conn.execute(
                    "DELETE FROM rebuild_chunks WHERE rowid IN "
                    "(SELECT rowid FROM rebuild_chunks LIMIT ?)",
                    (_REBUILD_BATCH_SIZE,),
                ).rowcount
            if deleted == 0:
                return

    @classmethod
    def _require_checkpoint(
        cls,
        conn: sqlite3.Connection,
        expected: tuple[int, str, bool],
    ) -> None:
        if cls._rebuild_checkpoint(conn) != expected:
            raise RuntimeError("semantic rebuild checkpoint changed; retry the rebuild")

    @staticmethod
    def _write_rebuild_progress(conn: sqlite3.Connection, processed_count: int, digest: str) -> None:
        conn.executemany(
            "INSERT INTO rebuild_state (key, value) VALUES (?, ?) "
            "ON CONFLICT (key) DO UPDATE SET value=excluded.value",
            (("processed_count", str(processed_count)), ("prefix_digest", digest)),
        )

    def _start_rebuild(self) -> tuple[int, str, bool]:
        while True:
            with self._connection() as conn:
                conn.execute("BEGIN IMMEDIATE")
                checkpoint = self._rebuild_checkpoint(conn)
                if checkpoint[2]:
                    return checkpoint
                deleted = conn.execute(
                    "DELETE FROM rebuild_chunks WHERE rowid IN "
                    "(SELECT rowid FROM rebuild_chunks LIMIT ?)",
                    (_REBUILD_BATCH_SIZE,),
                ).rowcount
                if deleted == 0:
                    self._write_rebuild_progress(conn, 0, _EMPTY_REBUILD_DIGEST)
                    return 0, _EMPTY_REBUILD_DIGEST, True

    def _save_rebuild_batch(
        self,
        rows: list[tuple[str, str, str, str, tuple[float, ...] | None]],
        processed_count: int,
        digest: str,
        expected: tuple[int, str, bool],
    ) -> tuple[int, str, bool]:
        with self._connection() as conn:
            conn.execute("BEGIN IMMEDIATE")
            self._require_checkpoint(conn, expected)
            for row in rows:
                self._store_chunk(conn, row, staging=True)
            self._write_rebuild_progress(conn, processed_count, digest)
        return processed_count, digest, True

    def _discard_rebuild_checkpoint(self, expected: tuple[int, str, bool]) -> None:
        with self._connection() as conn:
            conn.execute("BEGIN IMMEDIATE")
            self._require_checkpoint(conn, expected)
            self._clear_rebuild_state(conn)
        self._clear_stale_rebuild_chunks()

    def _publish_rebuild(self, expected: tuple[int, str, bool]) -> None:
        with self._connection() as conn:
            conn.execute("BEGIN IMMEDIATE")
            self._require_checkpoint(conn, expected)
            dimension = self._dimension(conn, staging=True)
            conn.execute("DELETE FROM chunks")
            conn.execute(
                "INSERT INTO chunks (source_ref, chunk_id, text, metadata, embedding) "
                "SELECT source_ref, chunk_id, text, metadata, embedding FROM rebuild_chunks"
            )
            conn.execute("DELETE FROM archive_state")
            if dimension is not None:
                conn.execute(
                    "INSERT INTO archive_state (key, value) VALUES ('vector_dimension', ?)",
                    (str(dimension),),
                )
            self._clear_rebuild_state(conn)

    def upsert(self, chunk: ArchiveChunk) -> None:
        row = self._validated_chunk(chunk)
        with self._connection() as conn:
            conn.execute("BEGIN IMMEDIATE")
            self._clear_rebuild_state(conn)
            self._store_chunk(conn, row)
        self._clear_stale_rebuild_chunks()

    def delete(self, source_ref: str, chunk_id: str | None = None) -> int:
        source_ref = self._validate_ref(source_ref, "source_ref", _MAX_SOURCE_REF)
        if chunk_id is not None:
            chunk_id = self._validate_ref(chunk_id, "chunk_id", _MAX_CHUNK_ID)
        with self._connection() as conn:
            conn.execute("BEGIN IMMEDIATE")
            self._clear_rebuild_state(conn)
            if chunk_id is None:
                cursor = conn.execute("DELETE FROM chunks WHERE source_ref = ?", (source_ref,))
            else:
                cursor = conn.execute(
                    "DELETE FROM chunks WHERE source_ref = ? AND chunk_id = ?", (source_ref, chunk_id)
                )
            self._clear_unused_dimension(conn)
            deleted = cursor.rowcount
        self._clear_stale_rebuild_chunks()
        return deleted

    def reset(self) -> None:
        with self._connection() as conn:
            conn.execute("BEGIN IMMEDIATE")
            conn.execute("DELETE FROM chunks")
            conn.execute("DELETE FROM archive_state")
            self._clear_rebuild_state(conn)
        self._clear_stale_rebuild_chunks()

    def rebuild(self, chunks: Iterable[ArchiveChunk]) -> None:
        """Rebuild from a restartable stream, resuming when its saved prefix is unchanged."""
        expected = self._start_rebuild()
        saved_count, saved_digest, _ = expected
        replayed = 0
        digest = _EMPTY_REBUILD_DIGEST
        processed_count = 0
        batch: list[tuple[str, str, str, str, tuple[float, ...] | None]] = []

        for chunk in chunks:
            row = self._validated_chunk(chunk)
            if replayed < saved_count:
                replayed += 1
                digest = self._fingerprint_row(digest, row)
                if replayed == saved_count:
                    if digest != saved_digest:
                        self._discard_rebuild_checkpoint(expected)
                        raise ValueError("semantic rebuild checkpoint input changed")
                    processed_count = saved_count
                    digest = saved_digest
                continue

            digest = self._fingerprint_row(digest, row)
            processed_count += 1
            batch.append(row)
            if len(batch) == _REBUILD_BATCH_SIZE:
                expected = self._save_rebuild_batch(batch, processed_count, digest, expected)
                batch = []

        if replayed < saved_count:
            self._discard_rebuild_checkpoint(expected)
            raise ValueError("semantic rebuild checkpoint input changed: source ended before saved prefix")
        if batch:
            expected = self._save_rebuild_batch(batch, processed_count, digest, expected)
        self._publish_rebuild(expected)
        self._clear_stale_rebuild_chunks()

    @staticmethod
    def _tokens(text: str) -> set[str]:
        return {token.casefold() for token in _TOKEN.findall(text)}

    @staticmethod
    def _cosine(left: tuple[float, ...], right: tuple[float, ...]) -> float:
        left_scale = max(abs(value) for value in left)
        right_scale = max(abs(value) for value in right)
        left_unit = tuple(value / left_scale for value in left)
        right_unit = tuple(value / right_scale for value in right)
        dot = math.fsum(a * b for a, b in zip(left_unit, right_unit, strict=True))
        left_norm = math.sqrt(math.fsum(value * value for value in left_unit))
        right_norm = math.sqrt(math.fsum(value * value for value in right_unit))
        return min(1.0, max(-1.0, dot / (left_norm * right_norm)))

    @classmethod
    def _stored_vector(cls, value: str, expected_dimension: int) -> tuple[float, ...]:
        try:
            decoded = json.loads(value)
        except (TypeError, json.JSONDecodeError) as exc:
            raise ValueError("stored embedding is malformed") from exc
        vector = cls._validate_vector(decoded)
        if vector is None or len(vector) != expected_dimension:
            raise ValueError("stored embedding dimension is malformed")
        return vector

    def search(
        self,
        query: str,
        *,
        query_embedding: Sequence[float] | None = None,
        embedding_model_sha256: str | None = None,
        embedding_executable_sha256: str | None = None,
        top_k: int = 10,
    ) -> list[SearchResult]:
        if not isinstance(query, str) or len(query) > 4096:
            raise ValueError("query must be a string of at most 4096 characters")
        if isinstance(top_k, bool) or not isinstance(top_k, int) or not 1 <= top_k <= _MAX_TOP_K:
            raise ValueError(f"top_k must be between 1 and {_MAX_TOP_K}")
        query_vector = self._validate_vector(query_embedding)
        terms = self._tokens(query)
        if not terms and query_vector is None:
            raise ValueError("provide searchable query text or a query embedding")

        results: list[SearchResult] = []
        with self._connection() as conn:
            dimension = self._dimension(conn)
            for row in conn.execute(
                "SELECT source_ref, chunk_id, text, metadata, embedding FROM chunks"
            ):
                try:
                    metadata = json.loads(row["metadata"])
                except (TypeError, json.JSONDecodeError) as exc:
                    raise ValueError("stored metadata is malformed") from exc
                metadata, _ = self._validate_metadata(metadata)
                text_terms = self._tokens(row["text"])
                matches = terms & text_terms
                lexical_score = len(matches) / len(terms) if matches else None
                vector_score = None
                stored_vector = None
                embedding_matches = (
                    embedding_model_sha256 is None
                    or metadata.get("embedding_model_sha256") == embedding_model_sha256
                ) and (
                    embedding_executable_sha256 is None
                    or metadata.get("embedding_executable_sha256") == embedding_executable_sha256
                )
                if row["embedding"] is not None and embedding_matches:
                    if dimension is None:
                        raise ValueError("stored embedding dimension is missing")
                    if query_vector is not None and len(query_vector) != dimension:
                        raise ValueError("query embedding dimension does not match this index")
                    stored_vector = self._stored_vector(row["embedding"], dimension)
                if query_vector is not None and stored_vector is not None:
                    vector_score = self._cosine(query_vector, stored_vector)
                if lexical_score is None and vector_score is None:
                    continue
                scores = [score for score in (lexical_score, vector_score) if score is not None]
                score = math.fsum(scores) / len(scores)
                evidence = "hybrid" if lexical_score is not None and vector_score is not None else (
                    "lexical" if lexical_score is not None else "vector"
                )
                results.append(SearchResult(
                    source_ref=row["source_ref"],
                    chunk_id=row["chunk_id"],
                    text=row["text"],
                    metadata=metadata,
                    score=score,
                    lexical_score=lexical_score,
                    vector_score=vector_score,
                    evidence=evidence,
                ))
        results.sort(key=lambda item: (-item.score, item.source_ref.casefold(), item.source_ref,
                                       item.chunk_id.casefold(), item.chunk_id))
        return results[:top_k]
