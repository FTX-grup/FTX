"""Pinned loader versions for FTX instances. Never install into the user's vanilla directory."""
from __future__ import annotations

import json
import os
import re
import signal
import subprocess
import sys
import time
from collections.abc import Callable
from contextlib import suppress
from functools import lru_cache
from pathlib import Path
from xml.etree import ElementTree

import requests
from minecraft_launcher_lib._helper import get_library_path
from minecraft_launcher_lib.mod_loader import get_mod_loader

from launcher.core.file_storage import atomic_file
from launcher.core.java_manager import JavaManager
from launcher.core.launch_tasks import Progress
from launcher.core.minecraft_backend import MinecraftBackend, library_files, valid_arguments
from launcher.core.modpacks import LOADERS, Pack
from launcher.downloads.downloads import Spec, download_files, fetch_bytes, matches, noop
from launcher.i18n import tr
from launcher.paths import APP_DIR

_META = {"fabric": "https://meta.fabricmc.net/v2/versions/loader",
         "quilt": "https://meta.quiltmc.org/v3/versions/loader"}
_NEO = "https://maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge"
_FORGE = "https://maven.minecraftforge.net/net/minecraftforge/forge/maven-metadata.xml"
_PROMOS = "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json"
_INSTALL_TIMEOUT = 15 * 60
_INSTALL_POLL_INTERVAL = 0.2
_METADATA_TIMEOUT = (4, 10)


@lru_cache(maxsize=24)
def _metadata(url: str) -> list | dict | ElementTree.Element:
    """Cache only usable catalogs. A retry after malformed HTTP 200 must contact the server."""
    with requests.get(url, timeout=_METADATA_TIMEOUT) as response:
        response.raise_for_status()
        raw = response.content
    if url == _FORGE:
        root = ElementTree.fromstring(raw)
        if root.find("./versioning/versions") is None:
            raise ValueError(tr("loader_incompatible"))
        return root
    data = json.loads(raw)
    if url == _NEO:
        valid = (isinstance(data, dict) and isinstance(data.get("versions"), list)
                 and all(isinstance(v, str) and v for v in data["versions"]))
    elif url == _PROMOS:
        valid = (isinstance(data, dict) and isinstance(data.get("promos"), dict)
                 and all(isinstance(v, str) for v in data["promos"].values()))
    else:
        valid = isinstance(data, list) and all(
            isinstance(item, dict) and isinstance(item.get("loader"), dict)
            and isinstance(item["loader"].get("version"), str) and item["loader"]["version"]
            and isinstance(item["loader"].get("stable", True), bool) for item in data
        )
    if not valid:
        raise ValueError(tr("loader_incompatible"))
    return data


def _neo_game(version: str) -> str:
    parts = version.split(".")
    if len(parts) < 3 or not parts[0].isdigit() or not parts[1].isdigit() or parts[0] == "0":
        return ""
    if int(parts[0]) >= 26:
        return ".".join(parts[:3]).removesuffix(".0")
    return "1." + ".".join(parts[:2]).removesuffix(".0")


def _sort_key(version: str) -> tuple:
    release, _, suffix = version.partition("-")
    return tuple(map(int, re.findall(r"\d+", release))), not suffix, tuple(map(int, re.findall(r"\d+", suffix)))


def loader_versions(loader: str, game: str) -> tuple[list[str], str]:
    """Return newest first and the recommended stable choice, if one exists."""
    versions = []
    stable = set()
    recommended = ""
    if loader in _META:
        for item in _metadata(f"{_META[loader]}/{game}"):
            entry = item["loader"]
            version = entry["version"]
            versions.append(version)
            if entry.get("stable", "-" not in version):
                stable.add(version)
    elif loader == "neoforge":
        versions = [v for v in _metadata(_NEO)["versions"] if _neo_game(v) == game]
        stable = {v for v in versions if "-" not in v}
    elif loader == "forge":
        root = _metadata(_FORGE)
        versions = [v.text.split("-", 1)[1] for v in root.findall("./versioning/versions/version")
                    if v.text and v.text.startswith(game + "-")]
        with suppress(requests.RequestException, ValueError, KeyError):
            recommended = _metadata(_PROMOS)["promos"].get(f"{game}-recommended", "")
        stable = {v for v in versions if not re.search("beta|alpha|rc", v, re.I)}
    versions = sorted(set(versions), key=_sort_key, reverse=True)
    if recommended not in versions:
        recommended = next((v for v in versions if v in stable), "")
    return versions, recommended


def _profile_files(
    pack: Pack, root: Path, manifest: Path, data: Spec, check: Callable[[], None],
) -> dict[Path, Spec]:
    """Only the loader-specific files. The canonical game JAR is checked with its own manifest."""
    if (data.get("id") != manifest.stem or data.get("inheritsFrom", pack.game) != pack.game
            or not isinstance(data.get("mainClass"), str) or not data["mainClass"].strip()
            or not isinstance(data.get("libraries", []), list) or not valid_arguments(data, inherited=True)):
        raise ValueError(tr("loader_mismatch"))
    files, _ = library_files(root, data.get("libraries", []), check)
    if pack.loader in _META:
        if data.get("inheritsFrom") != pack.game or data.get("jar") != pack.game or "libraries" not in data:
            raise ValueError(tr("loader_mismatch"))
        libraries = (root / "libraries").resolve()
        for library in data["libraries"]:
            path = Path(get_library_path(library["name"], root))
            if path in files and not files[path].get("url"):
                relative = path.resolve().relative_to(libraries).as_posix()
                repo = library.get("url") or "https://libraries.minecraft.net/"
                files[path] = {**files[path], "url": repo.rstrip("/") + "/" + relative}
    elif data.get("jar", manifest.stem) != pack.game:
        if data.get("jar", manifest.stem) != manifest.stem:
            raise ValueError(tr("loader_mismatch"))
        files[manifest.with_suffix(".jar")] = {}
    return files


def _local_profile(
    pack: Pack, root: Path, manifest: Path, check: Callable[[], None],
) -> dict[Path, Spec] | None:
    try:
        return _profile_files(pack, root, manifest, json.loads(manifest.read_bytes()), check)
    except InterruptedError:
        raise
    except (OSError, ValueError, RecursionError, KeyError, AttributeError, TypeError, IndexError):
        return None


def _profile_ready(pack: Pack, root: Path, manifest: Path, check: Callable[[], None]) -> bool:
    files = _local_profile(pack, root, manifest, check)
    if files is None:
        return False
    for path, spec in files.items():
        check()
        if not matches(path, spec):
            return False
    return True


def _install_meta(pack: Pack, root: Path, manifest: Path, task: Progress) -> None:
    """Fabric and Quilt publish ready-to-use client profiles and Maven libraries."""
    files = _local_profile(pack, root, manifest, task.check)
    if files is None:
        url = f"{_META[pack.loader]}/{pack.game}/{pack.version}/profile/json"
        data = json.loads(fetch_bytes({"url": url}, task.check))
        if not isinstance(data, dict) or data.get("inheritsFrom") != pack.game:
            raise ValueError(tr("loader_incompatible"))
        data.update(id=manifest.stem, jar=pack.game)
        files = _profile_files(pack, root, manifest, data, task.check)
    else:
        data = None
    download_files(files, tr("loader_downloading", loader=LOADERS[pack.loader]), task.callbacks())
    task.check()
    if data is not None:
        with atomic_file(manifest) as stream:
            stream.write(json.dumps(data).encode())


def _install_forge(pack: Pack, root: Path, java: str, manifest: Path, task: Progress) -> bool:
    marker = manifest.with_suffix(".installed")
    if marker.is_file() and _profile_ready(pack, root, manifest, task.check):
        return True
    task.check()
    marker.unlink(missing_ok=True)
    # The installer invokes Java processors and performs blocking network I/O.
    # Keep it outside Tk and bound its lifetime independently of the game.
    command = [sys.executable, "-B", "-m", "launcher.downloads.forge_install", pack.loader,
               pack.game, pack.version, str(root), java]
    with subprocess.Popen(command, cwd=APP_DIR, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
                          start_new_session=os.name != "nt",
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as child:
        deadline = time.monotonic() + _INSTALL_TIMEOUT
        try:
            while child.poll() is None:
                task.check()
                if time.monotonic() > deadline:
                    raise RuntimeError(tr("loader_timeout"))
                time.sleep(_INSTALL_POLL_INTERVAL)
        finally:
            if child.poll() is None:
                # The worker may be waiting for a Java installer. Stop only its own process tree.
                with suppress(OSError, subprocess.TimeoutExpired):
                    if os.name == "nt":
                        taskkill = Path(os.environ["SYSTEMROOT"]) / "System32" / "taskkill.exe"
                        subprocess.run([str(taskkill), "/PID", str(child.pid), "/T", "/F"], timeout=5,
                                       creationflags=subprocess.CREATE_NO_WINDOW, capture_output=True, check=False)
                    else:
                        os.killpg(child.pid, signal.SIGKILL)
                if child.poll() is None:
                    child.kill()
        if child.returncode or not _profile_ready(pack, root, manifest, task.check):
            return False
    task.check()
    marker.touch()
    return True


def _target(pack: Pack) -> str:
    if pack.loader == "vanilla":
        return pack.game
    return get_mod_loader(pack.loader).get_installed_version(pack.game, pack.version)


class PackRuntime:
    """Read-only runtime discovery. Share an instance across one catalog scan."""

    def __init__(self, root: Path, manual: str = "") -> None:
        self.root = root
        self.manual = manual
        self.backend = MinecraftBackend(root)
        self.java = JavaManager(root)
        self._games: dict[str, str | None] = {}

    def _local_java(self, game: str, check: Callable[[], None]) -> str | None:
        if not self.backend.installed(game, check):
            return None
        # Propagate invalid manual choices so the catalog can offer Java settings.
        candidate = self.java.best_for_version(game, self.manual, check=check)
        return candidate["path"] if candidate else None

    def _loader_ready(self, pack: Pack, check: Callable[[], None]) -> bool:
        if pack.loader == "vanilla":
            return True
        target = _target(pack)
        profile = self.root / "versions" / target / f"{target}.json"
        if pack.loader not in _META and not profile.with_suffix(".installed").is_file():
            return False
        return _profile_ready(pack, self.root, profile, check)

    def ready(self, pack: Pack, check: Callable[[], None] = noop) -> bool:
        check()
        if pack.game not in self._games:
            self._games[pack.game] = self._local_java(pack.game, check)
        return bool(self._games[pack.game]) and self._loader_ready(pack, check)

    def local(
        self, pack: Pack, check: Callable[[], None] = noop,
    ) -> tuple[MinecraftBackend, str, str] | None:
        """Recheck on launch even when this instance has already scanned the catalog."""
        java = self._local_java(pack.game, check)
        if not java or not self._loader_ready(pack, check):
            return None
        check()
        return self.backend, _target(pack), java


def prepare_pack(pack: Pack, root: Path, manual: str, task: Progress) -> tuple[MinecraftBackend, str, str]:
    """Install the shared pack runtime on demand; each instance still has its own gameDir."""
    backend = MinecraftBackend(root)
    task.status(tr("game_preparing", game=pack.game))
    backend.install(pack.game, task.callbacks())
    task.maximum(0)
    task.status(tr("checking_java"))
    java = JavaManager(root).ensure_for_version(pack.game, manual, task.callbacks())["path"]
    task.check()
    target = _target(pack)
    if pack.loader != "vanilla":
        manifest = root / "versions" / target / f"{target}.json"
        task.maximum(0)
        task.status(tr("loader_installing", loader=LOADERS[pack.loader], version=pack.version))
        if pack.loader in _META:
            _install_meta(pack, root, manifest, task)
        elif not _install_forge(pack, root, java, manifest, task):
            raise RuntimeError(tr("loader_install_failed", loader=LOADERS[pack.loader], version=pack.version, game=pack.game))
    task.check()
    return backend, target, java
