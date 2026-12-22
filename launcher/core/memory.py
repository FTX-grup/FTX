"""Physical RAM and the Minecraft heap limits used by both settings and launch."""
from __future__ import annotations

import ctypes
import os
from dataclasses import dataclass


def installed_ram_mb() -> int | None:
    """Read installed memory once per launcher session, independent of current load."""
    try:
        if os.name == "nt":
            installed = ctypes.c_ulonglong()
            query = ctypes.WinDLL("kernel32").GetPhysicallyInstalledSystemMemory
            query.argtypes = [ctypes.POINTER(ctypes.c_ulonglong)]
            query.restype = ctypes.c_int
            if not query(ctypes.byref(installed)):
                return None
            total = installed.value // 1024
        else:
            total = os.sysconf("SC_PHYS_PAGES") * os.sysconf("SC_PAGE_SIZE") // (1024 * 1024)
    except (AttributeError, OSError, ValueError):
        return None
    return total if total > 0 else None


@dataclass(frozen=True)
class RamLimits:
    total_mb: int | None

    @property
    def default_mb(self) -> int:
        return max(1, self.total_mb // 2) if self.total_mb else 4096

    @property
    def minimum_mb(self) -> int:
        return min(1024, self.default_mb)

    @property
    def maximum_mb(self) -> int:
        if not self.total_mb:
            return 16384
        # Leave at least 1 GiB outside the Java heap on PCs with 2 GiB or more.
        return max(self.default_mb, (self.total_mb - 1024) // 512 * 512)

    def clamp(self, mb: int) -> int:
        if mb == self.default_mb:
            return mb
        if mb <= self.minimum_mb:
            return self.minimum_mb
        if mb >= self.maximum_mb:
            return self.maximum_mb
        return round(mb / 512) * 512
