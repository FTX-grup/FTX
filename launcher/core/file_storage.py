"""Atomic commits and interprocess coordination for local launcher data."""
import os
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from tempfile import mkstemp
from typing import BinaryIO


@contextmanager
def directory_lock(directory: Path) -> Iterator[None]:
    """Serialize writers across processes even when os.replace changes a file's identity."""
    directory.mkdir(parents=True, exist_ok=True)
    if os.name != "nt":
        import fcntl

        fd = os.open(directory, os.O_RDONLY)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX)
            yield
        finally:
            os.close(fd)
        return

    import ctypes
    import hashlib
    from ctypes import wintypes

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateMutexW.argtypes = (wintypes.LPVOID, wintypes.BOOL, wintypes.LPCWSTR)
    kernel.CreateMutexW.restype = wintypes.HANDLE
    kernel.WaitForSingleObject.argtypes = (wintypes.HANDLE, wintypes.DWORD)
    kernel.WaitForSingleObject.restype = wintypes.DWORD
    kernel.ReleaseMutex.argtypes = kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
    key = hashlib.sha256(os.fsencode(os.path.normcase(directory.resolve()))).hexdigest()
    handle = kernel.CreateMutexW(None, False, rf"Local\FTX-{key}")
    if not handle:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        # An abandoned mutex also grants ownership. Re-read the last atomic commit.
        result = kernel.WaitForSingleObject(handle, 2000)
        if result == 0x102:  # WAIT_TIMEOUT
            raise TimeoutError(str(directory))
        if result not in (0, 0x80):  # WAIT_OBJECT_0, WAIT_ABANDONED
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            yield
        finally:
            kernel.ReleaseMutex(handle)
    finally:
        kernel.CloseHandle(handle)


@contextmanager
def atomic_file(path: Path) -> Iterator[BinaryIO]:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temporary = mkstemp(dir=path.parent, suffix=".part")
    try:
        with os.fdopen(fd, "w+b") as output:
            yield output
        os.replace(temporary, path)
    finally:
        Path(temporary).unlink(missing_ok=True)
