"""Background operations share progress snapshots with Tk, never widgets."""
from __future__ import annotations

import subprocess
from collections.abc import Callable
from pathlib import Path
from threading import Lock

from launcher.i18n import tr


class Cancelled(Exception):
    pass


class IncompleteInstall(Exception):
    pass


class GameExit(Exception):
    def __init__(self, code: int, log: Path | None) -> None:
        self.log = log
        text = tr("game_exit", code=code)
        if log:
            hint = _diagnosis(log)
            if hint:
                text += f"\n{hint}"
        super().__init__(text)


def _diagnosis(path: Path) -> str:
    # Show only known diagnostics. Game logs can contain private chat or IDs.
    try:
        with path.open("rb") as stream:
            stream.seek(max(0, path.stat().st_size - 65536))
            tail = stream.read().lower()
    except OSError:
        return ""
    for marker, reason in (
        (b"outofmemoryerror", tr("log_memory")),
        (b"unsupportedclassversionerror", tr("log_java")),
        (b"glfw error", tr("log_glfw")),
        (b"noclassdeffounderror", tr("log_class")),
    ):
        if marker in tail:
            return reason
    return ""


def _log_stamp(path: Path) -> int | None:
    try:
        return path.stat().st_mtime_ns
    except OSError:
        return None


def run_game(command: list[str], folder: Path, on_start: Callable[[], None]) -> None:
    log = folder / "logs" / "latest.log"
    previous = _log_stamp(log)
    try:
        process = subprocess.Popen(command, cwd=folder, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    except OSError as error:
        raise RuntimeError(tr("java_start_failed", reason=error.strerror or tr("java_check_path"))) from None
    on_start()
    code = process.wait()
    if code:
        current = _log_stamp(log)
        raise GameExit(code, log if current and current != previous else None)


class Progress:
    """Coalesce frequent download callbacks and serialize cancel vs. game start."""
    def __init__(self) -> None:
        self._lock = Lock()
        self._cancelled = False
        self._launching = False
        self._status = tr("preparing")
        self._value = self._total = 0

    def cancel(self) -> bool:
        with self._lock:
            if self._launching:
                return False
            self._cancelled = True
            return True

    def check(self) -> None:
        with self._lock:
            if self._cancelled:
                raise Cancelled

    def begin_launch(self) -> None:
        with self._lock:
            if self._cancelled:
                raise Cancelled
            self._launching = True
            self._status = tr("launching")
            self._total = 0

    def status(self, text: str) -> None:
        with self._lock:
            self._status = text

    def maximum(self, value: int) -> None:
        with self._lock:
            self._total = max(0, value)
            self._value = 0

    def progress(self, value: int) -> None:
        with self._lock:
            self._value = value

    def snapshot(self) -> tuple[str, int]:
        with self._lock:
            if self._cancelled:
                return tr("cancelling"), 0
            if self._total:
                percent = max(0, min(100, self._value * 100 // self._total))
                return f"{self._status}: {percent}%", percent
            return self._status, 0

    def callbacks(self) -> dict[str, Callable]:
        return {"setStatus": self.status, "setProgress": self.progress, "setMax": self.maximum,
                "checkCancelled": self.check}
