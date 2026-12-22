"""Opt-in, Windows user-bound storage for the FTX Minecraft session."""
from __future__ import annotations

import ctypes
import json
import os
from dataclasses import asdict
from pathlib import Path

from launcher.auth.ely_auth import ElySession
from launcher.core.file_storage import atomic_file
from launcher.i18n import tr


class _Blob(ctypes.Structure):
    _fields_ = [("size", ctypes.c_uint32), ("data", ctypes.c_void_p)]


def _dpapi(data: bytes, *, encrypt: bool) -> bytes:
    crypt = ctypes.WinDLL("crypt32", use_last_error=True)
    convert = crypt.CryptProtectData if encrypt else crypt.CryptUnprotectData
    convert.argtypes = [
        ctypes.POINTER(_Blob), ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p,
        ctypes.c_void_p, ctypes.c_uint32, ctypes.POINTER(_Blob),
    ]
    convert.restype = ctypes.c_int
    free = ctypes.WinDLL("kernel32").LocalFree
    free.argtypes = [ctypes.c_void_p]
    free.restype = ctypes.c_void_p
    buf = ctypes.create_string_buffer(data)
    source = _Blob(len(data), ctypes.addressof(buf))
    result = _Blob()
    # CRYPTPROTECT_UI_FORBIDDEN, with DPAPI's default current-user scope.
    if not convert(ctypes.byref(source), None, None, None, None, 1, ctypes.byref(result)):
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        return ctypes.string_at(result.data, result.size)
    finally:
        free(result.data)


class SessionStore:
    def __init__(self) -> None:
        local = os.environ.get("LOCALAPPDATA")
        self.path = Path(local) / "FTX" / "ely-session.dat" if os.name == "nt" and local else None

    def load(self) -> ElySession | None:
        if self.path is None:
            return None
        try:
            data = self.path.read_bytes()
        except FileNotFoundError:
            return None
        try:
            raw = _dpapi(data, encrypt=False)
            session = ElySession(**json.loads(raw))
            if not all(isinstance(value, str) and value for value in asdict(session).values()):
                raise ValueError
            return session
        except (OSError, ValueError, TypeError):
            raise OSError(tr("ely_restore_failed")) from None

    def save(self, session: ElySession) -> None:
        if self.path is None:
            raise OSError(tr("ely_save_unavailable"))
        data = _dpapi(json.dumps(asdict(session)).encode(), encrypt=True)
        with atomic_file(self.path) as output:
            output.write(data)

    def clear(self) -> None:
        if self.path is not None:
            self.path.unlink(missing_ok=True)
