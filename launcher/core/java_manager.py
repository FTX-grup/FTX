"""Local Java discovery and verification. Only ensure_for_version may install a JVM."""
from __future__ import annotations

import json
import os
import re
import subprocess
import threading
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import TypedDict

from minecraft_launcher_lib.exceptions import PlatformNotSupported, VersionNotFound

from launcher.downloads import runtime_download as runtime
from launcher.downloads.downloads import noop
from launcher.i18n import tr


class JavaCandidate(TypedDict):
    path: str
    major: int
    version: str


class JavaManager:
    _VERSION = re.compile(r'\bversion\s+"(?:1\.)?(\d{1,3})[.+_"\-]', re.IGNORECASE)

    def __init__(self, minecraft_dir: Path) -> None:
        self.minecraft_dir = minecraft_dir
        self._probe_lock = threading.Lock()
        self._probes: dict[Path, tuple[int, int, int]] = {}

    @staticmethod
    def _no_console_options() -> dict[str, int]:
        return {"creationflags": subprocess.CREATE_NO_WINDOW} if os.name == "nt" else {}

    def probe(self, executable: str | Path) -> JavaCandidate | None:
        """Read the version from java.exe even if the user chose its GUI counterpart."""
        try:
            path = Path(executable).expanduser().absolute()
        except (OSError, RuntimeError, ValueError):
            return None
        if path.name.lower() not in {"java", "java.exe", "javaw.exe"} or not path.is_file():
            return None
        console = path.with_name("java.exe") if path.name.lower() == "javaw.exe" else path
        try:
            # A settings rescan and game preparation may find the same executable.
            with self._probe_lock:
                key = console.resolve(strict=True)
                stat = key.stat()
                cached = self._probes.get(key)
                signature = (stat.st_mtime_ns, stat.st_size)
                if cached and cached[:2] == signature:
                    major = cached[2]
                else:
                    result = subprocess.run(
                        [str(console), "-version"],
                        stdin=subprocess.DEVNULL, capture_output=True, text=True, errors="replace",
                        timeout=5, check=True, **self._no_console_options(),
                    )
                    match = self._VERSION.search(f"{result.stderr}\n{result.stdout}")
                    if not match or result.returncode:
                        return None
                    major = int(match[1])
                    self._probes[key] = (*signature, major)
        except (OSError, subprocess.SubprocessError):
            return None
        return {"path": str(path), "major": major, "version": f"Java {major}"}

    @staticmethod
    def _launch_path(executable: Path) -> Path:
        if executable.name.lower() == "java.exe":
            windowless = executable.with_name("javaw.exe")
            if windowless.is_file():
                return windowless
        return executable

    def _bin_dirs(self) -> Iterator[Path]:
        # Limit discovery to Java installation layouts. PATH entries are never walked.
        yield from (self.minecraft_dir / "runtime").rglob("bin")
        if home := os.environ.get("JAVA_HOME"):
            yield Path(home) / "bin"
            yield Path(home) / "jre" / "bin"
        for entry in os.environ.get("PATH", "").split(os.pathsep):
            if directory := entry.strip().strip('"'):
                yield Path(directory)
        if os.name == "nt":
            programs = Path(os.environ.get("PROGRAMFILES", r"C:\Program Files"))
            for vendor in ("Java", "Eclipse Adoptium", "BellSoft", "Azul", "Amazon Corretto"):
                yield from (programs / vendor).glob("*/bin")
            yield from (programs / "Microsoft").glob("jdk*/bin")
            yield from (Path(os.environ.get("PROGRAMFILES(X86)", r"C:\Program Files (x86)")) / "Java").glob("*/bin")
            if profile := os.environ.get("USERPROFILE"):
                yield from (Path(profile) / ".jdks").glob("*/bin")
        else:
            yield from Path("/usr/lib/jvm").glob("*/bin")
            yield from Path("/Library/Java/JavaVirtualMachines").glob("*/Contents/Home/bin")

    def scan(self, skip: Path | None = None, *, check: Callable[[], None] = noop) -> list[JavaCandidate]:
        """Discover current installations, reusing version checks for unchanged binaries."""
        results: list[JavaCandidate] = []
        seen: set[Path] = set()
        for directory in self._bin_dirs():
            check()
            executable = directory / ("java.exe" if os.name == "nt" else "java")
            try:
                canonical = executable.resolve(strict=True)
            except (OSError, ValueError):
                continue
            if canonical in seen or (skip and canonical.is_relative_to(skip)):
                continue
            seen.add(canonical)
            if candidate := self.probe(self._launch_path(executable)):
                results.append(candidate)
        return results

    @staticmethod
    def required_major(version: str) -> int:
        """Fallback for versions without a local Java requirement."""
        match = re.match(r"^(\d+)\.(\d+)(?:\.(\d+))?", version)
        if not match:
            return 17
        major, minor, patch = (int(part or 0) for part in match.groups())
        if major >= 26:
            return 25
        if major == 1 and minor <= 16:
            return 8
        if major == 1 and (minor, patch) >= (20, 5):
            return 21
        return 17

    def _requirements(self, version: str) -> tuple[int, str | None]:
        manifest = self.minecraft_dir / "versions" / version / f"{version}.json"
        fallback = self.required_major(version)
        try:
            data = json.loads(manifest.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return fallback, None
        info = data.get("javaVersion") if isinstance(data, dict) else None
        if not isinstance(info, dict):
            return fallback, None
        major = info.get("majorVersion")
        if not isinstance(major, int) or isinstance(major, bool) or major < 1:
            major = fallback
        component = info.get("component")
        if not isinstance(component, str) or not re.fullmatch(r"[\w-]+", component):
            component = None
        return major, component

    @staticmethod
    def compatible_majors(required: int) -> tuple[int, ...]:
        return (16, 17) if required == 16 else (required,)

    def _manual(self, path: str | Path, required: int | None) -> JavaCandidate:
        candidate = self.probe(path)
        if not candidate:
            raise ValueError(tr("java_invalid"))
        if required and candidate["major"] not in self.compatible_majors(required):
            raise ValueError(
                tr("java_incompatible", selected=candidate["major"], required=required)
            )
        return candidate

    def validate_manual(self, path: str | Path, version: str = "") -> JavaCandidate:
        return self._manual(path, self._requirements(version)[0] if version else None)

    def _bundled(self, component: str, required: int, check: Callable[[], None]) -> JavaCandidate | None:
        path = runtime.get_executable_path(component, self.minecraft_dir)
        if path and runtime.bundled_ready(component, self.minecraft_dir, check):
            check()
            candidate = self.probe(self._launch_path(Path(path)))
            if candidate and candidate["major"] in self.compatible_majors(required):
                return candidate
        return None

    def best_for_version(
        self, version: str, manual_path: str = "", *, check: Callable[[], None] = noop,
    ) -> JavaCandidate | None:
        """Use local files only. A manual choice must never silently become automatic."""
        check()
        required, component = self._requirements(version)
        if manual_path:
            return self._manual(manual_path, required)
        if component and (candidate := self._bundled(component, required, check)):
            return candidate
        skip = (self.minecraft_dir / "runtime" / component).resolve() if component else None
        candidates = self.scan(skip, check=check)
        for major in self.compatible_majors(required):
            for candidate in candidates:
                if candidate["major"] == major:
                    return candidate
        return None

    @staticmethod
    def _runtime_component_for(major: int, check_cancelled: Callable[[], None]) -> str:
        matches = []
        for component in runtime.get_jvm_runtimes(check_cancelled):
            check_cancelled()
            try:
                info = runtime.get_jvm_runtime_information(component)
            except (PlatformNotSupported, VersionNotFound):
                continue
            match = re.match(r"(?:1\.)?(\d+)", info["name"])
            if match and int(match[1]) == major:
                matches.append((info["released"], component))
        if not matches:
            raise RuntimeError(tr("java_missing", major=major))
        return max(matches)[1]

    def ensure_for_version(
        self, version: str, manual_path: str, callback: dict[str, Callable[..., None]]
    ) -> JavaCandidate:
        check_cancelled = callback.get("checkCancelled", noop)
        if candidate := self.best_for_version(version, manual_path, check=check_cancelled):
            check_cancelled()
            return candidate
        check_cancelled()
        required, component = self._requirements(version)
        if not component:
            component = self._runtime_component_for(required, check_cancelled)
        callback.get("setStatus", noop)(tr("java_download", required=required))
        callback.get("setMax", noop)(0)
        check_cancelled()
        runtime.install_jvm_runtime(component, self.minecraft_dir, callback=callback)
        check_cancelled()
        candidate = self._bundled(component, required, check_cancelled)
        if not candidate:
            raise RuntimeError(tr("java_incomplete", required=required))
        return candidate
