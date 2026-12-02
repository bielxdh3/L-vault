"""Read regular files through anchored, reparse-rejecting handles."""

from __future__ import annotations

import os
import stat
from contextlib import ExitStack, contextmanager
from pathlib import Path
from typing import BinaryIO, Iterator


@contextmanager
def open_regular_nofollow(path: Path) -> Iterator[BinaryIO]:
    if not path.is_absolute() or len(path.parts) < 2 or ".." in path.parts:
        raise ValueError("unsafe object path")
    if os.name == "nt":
        with _open_windows(path) as stream:
            yield stream
    else:
        with _open_posix(path) as stream:
            yield stream


@contextmanager
def _open_posix(path: Path) -> Iterator[BinaryIO]:
    if not hasattr(os, "O_NOFOLLOW") or not hasattr(os, "O_DIRECTORY") or os.open not in os.supports_dir_fd:
        raise ValueError("handle-relative no-follow opening unavailable")
    directory = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    with ExitStack() as stack:
        parent = os.open(path.anchor, directory)
        stack.callback(os.close, parent)
        for name in path.parts[1:-1]:
            parent = os.open(name, directory, dir_fd=parent)
            stack.callback(os.close, parent)
        leaf = path.name
        fd = os.open(leaf, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        stack.callback(os.close, fd)
        opened = os.fstat(fd)
        if not stat.S_ISREG(opened.st_mode):
            raise ValueError("object is not a regular file")
        current = os.stat(leaf, dir_fd=parent, follow_symlinks=False)
        if not os.path.samestat(opened, current) or not stat.S_ISREG(current.st_mode):
            raise ValueError("object name changed during opening")
        with os.fdopen(fd, "rb", closefd=False) as stream:
            yield stream


@contextmanager
def _open_windows(path: Path) -> Iterator[BinaryIO]:
    import ctypes as ct
    import msvcrt
    from ctypes import wintypes as w

    # Restrict the anchor to an ordinary drive path. No UNC, device namespaces,
    # alternate streams, or names with Win32's implicit trailing normalization.
    names = path.parts[1:]
    if (len(path.drive) != 2 or path.drive[1] != ":" or not path.drive[0].isascii()
            or not path.drive[0].isalpha()
            or any(":" in name or name.endswith((" ", ".")) for name in names)):
        raise ValueError("unsupported Windows object path")

    class UnicodeString(ct.Structure):
        _fields_ = [("Length", w.USHORT), ("MaximumLength", w.USHORT), ("Buffer", w.LPWSTR)]

    class ObjectAttributes(ct.Structure):
        _fields_ = [("Length", w.ULONG), ("RootDirectory", w.HANDLE),
                    ("ObjectName", ct.POINTER(UnicodeString)), ("Attributes", w.ULONG),
                    ("SecurityDescriptor", w.LPVOID), ("SecurityQualityOfService", w.LPVOID)]

    class IoStatusBlock(ct.Structure):
        _fields_ = [("StatusOrPointer", w.LPVOID), ("Information", ct.c_size_t)]

    class AttributeTagInfo(ct.Structure):
        _fields_ = [("FileAttributes", w.DWORD), ("ReparseTag", w.DWORD)]

    kernel = ct.WinDLL("kernel32", use_last_error=True)
    ntdll = ct.WinDLL("ntdll")
    create = kernel.CreateFileW
    create.argtypes = [w.LPCWSTR, w.DWORD, w.DWORD, w.LPVOID, w.DWORD, w.DWORD, w.HANDLE]
    create.restype = w.HANDLE
    close = kernel.CloseHandle
    close.argtypes = [w.HANDLE]
    close.restype = w.BOOL
    attributes = kernel.GetFileInformationByHandleEx
    attributes.argtypes = [w.HANDLE, ct.c_int, w.LPVOID, w.DWORD]
    attributes.restype = w.BOOL
    final_path = kernel.GetFinalPathNameByHandleW
    final_path.argtypes = [w.HANDLE, w.LPWSTR, w.DWORD, w.DWORD]
    final_path.restype = w.DWORD
    file_type = kernel.GetFileType
    file_type.argtypes = [w.HANDLE]
    file_type.restype = w.DWORD
    nt_open = ntdll.NtCreateFile
    nt_open.argtypes = [ct.POINTER(w.HANDLE), w.ULONG, ct.POINTER(ObjectAttributes),
                        ct.POINTER(IoStatusBlock), w.LPVOID, w.ULONG, w.ULONG,
                        w.ULONG, w.ULONG, w.LPVOID, w.ULONG]
    nt_open.restype = ct.c_long
    dos_error = ntdll.RtlNtStatusToDosError
    dos_error.argtypes = [ct.c_long]
    dos_error.restype = w.ULONG

    file_read_attributes = 0x80
    synchronize = 0x100000
    read_data_or_list_directory = 1
    read_access = file_read_attributes | synchronize | read_data_or_list_directory
    share_read, share_write = 1, 2
    file_open = 1
    open_existing = 3
    backup_semantics, open_reparse_win32 = 0x02000000, 0x00200000
    directory_file, non_directory_file = 1, 0x40
    synchronous_io_nonalert, open_reparse_native = 0x20, 0x00200000
    case_insensitive, dont_reparse = 0x40, 0x1000
    directory_attribute, reparse_attribute = 0x10, 0x400
    file_attribute_tag_info, file_type_disk = 9, 1
    prefix = "\\\\?\\"

    def validate(handle: int, *, directory: bool) -> None:
        info = AttributeTagInfo()
        if not attributes(handle, file_attribute_tag_info, ct.byref(info), ct.sizeof(info)):
            raise ct.WinError(ct.get_last_error())
        if (file_type(handle) != file_type_disk or info.FileAttributes & reparse_attribute
                or bool(info.FileAttributes & directory_attribute) != directory):
            raise ValueError("object handle has unsafe attributes")

    with ExitStack() as stack:
        parent = create(prefix + path.anchor, read_access, share_read | share_write, None, open_existing,
                        backup_semantics | open_reparse_win32, None)
        if parent == w.HANDLE(-1).value:
            raise ct.WinError(ct.get_last_error())
        stack.callback(close, parent)
        validate(parent, directory=True)

        for index, name in enumerate(names):
            last = index == len(names) - 1
            size = len(name.encode("utf-16-le"))
            if size > 65532:
                raise ValueError("Windows object component is too long")
            buffer = ct.create_unicode_buffer(name)
            text = UnicodeString(size, size + 2, ct.cast(buffer, w.LPWSTR))
            obj = ObjectAttributes(ct.sizeof(ObjectAttributes), parent, ct.pointer(text),
                                   case_insensitive | dont_reparse, None, None)
            options = synchronous_io_nonalert | open_reparse_native | (non_directory_file if last else directory_file)
            native = w.HANDLE()
            status = nt_open(ct.byref(native), read_access, ct.byref(obj), ct.byref(IoStatusBlock()),
                             None, 0, share_read if last else share_read | share_write, file_open, options, None, 0)
            if status < 0:
                raise ct.WinError(dos_error(status))
            handle = native.value
            if not last:
                stack.callback(close, handle)
                validate(handle, directory=True)
                parent = handle
                continue
            try:
                validate(handle, directory=False)
                actual = ct.create_unicode_buffer(32768)
                length = final_path(handle, actual, len(actual), 0)
                if not length:
                    raise ct.WinError(ct.get_last_error())
                if length >= len(actual) or os.path.normcase(actual.value) != os.path.normcase(prefix + str(path)):
                    raise ValueError("opened Windows object has an unexpected location")
                fd = msvcrt.open_osfhandle(handle, os.O_RDONLY | os.O_BINARY)
            except BaseException:
                close(handle)
                raise
            stack.callback(os.close, fd)
            if not stat.S_ISREG(os.fstat(fd).st_mode):
                raise ValueError("object is not a regular file")
            with os.fdopen(fd, "rb", closefd=False) as stream:
                yield stream
