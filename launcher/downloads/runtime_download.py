"""Use Mojang's Java manifests with the same transfer policy as game files."""
from __future__ import annotations

import json
import os
import re
from collections.abc import Callable
from datetime import datetime
from pathlib import Path

from minecraft_launcher_lib.exceptions import PlatformNotSupported, VersionNotFound
from minecraft_launcher_lib.runtime import (
    _JVM_MANIFEST_URL,
    _get_jvm_platform_string,
)
from minecraft_launcher_lib.runtime import (
    get_executable_path as get_executable_path,
)

from launcher.core.file_storage import atomic_file
from launcher.downloads.downloads import (
    Callbacks,
    Spec,
    download_files,
    fetch_bytes,
    matches,
    noop,
)
from launcher.i18n import tr

_platform_catalog: dict[str, list[Spec]] | None = None


def _catalog(check: Callable[[], None]) -> dict[str, list[Spec]]:
    # All Java components come from the same document. Keep successful reads
    # only, without retaining a reference to an operation's cancellation hook.
    global _platform_catalog
    if _platform_catalog is None:
        document = json.loads(fetch_bytes({"url": _JVM_MANIFEST_URL}, check))
        _platform_catalog = document[_get_jvm_platform_string()]
    return _platform_catalog


def get_jvm_runtimes(check: Callable[[], None] = noop) -> list[str]:
    return list(_catalog(check))


def _release(component: str, check: Callable[[], None] = noop) -> Spec:
    versions = _catalog(check).get(component)
    if versions is None:
        raise VersionNotFound(component)
    if not versions:
        raise PlatformNotSupported()
    return versions[0]


def get_jvm_runtime_information(component: str) -> Spec:
    info = _release(component)["version"]
    return {"name": info["name"], "released": datetime.fromisoformat(info["released"])}


def _runtime_folder(component: str, root: Path) -> Path:
    if not re.fullmatch(r"[\w-]+", component):
        raise ValueError(tr("runtime_bad_name"))
    return root / "runtime" / component / _get_jvm_platform_string()


def bundled_ready(component: str, root: Path, check: Callable[[], None] = noop) -> bool:
    """Check the local Mojang inventory when available. Custom JVMs need a probe."""
    folder = _runtime_folder(component, root)
    index = folder / f"{component}.sha1"
    if not index.exists():
        return True
    try:
        entries = index.read_text(encoding="utf-8").splitlines()
        for line in entries:
            check()
            name, info = line.split(" /#// ", 1)
            if not matches(folder / component / name, {"sha1": info.split(" ", 1)[0]}):
                return False
        return bool(entries)
    except InterruptedError:
        raise
    except (OSError, ValueError):
        return False


def install_jvm_runtime(component: str, root: Path, callback: Callbacks) -> None:
    check = callback.get("checkCancelled", noop)
    check()
    folder = _runtime_folder(component, root)
    base = folder / component
    release = _release(component, check)
    manifest = json.loads(fetch_bytes(release["manifest"], check))["files"]
    root_path = base.resolve()
    files, links, executables = {}, {}, []
    for name, item in manifest.items():
        check()
        path = base / name
        if not path.resolve().is_relative_to(root_path):
            raise ValueError(tr("runtime_bad_path"))
        if item["type"] == "directory":
            path.mkdir(parents=True, exist_ok=True)
        elif item["type"] == "link":
            links[path] = item["target"]
        elif item["type"] == "file":
            files[path] = item["downloads"]["raw"]
            if item.get("executable") and os.name != "nt":
                executables.append(path)

    if not files:
        raise RuntimeError(tr("runtime_empty"))
    # Distinguish a first install interrupted after java.exe appeared from
    # a custom runtime that never had a Mojang inventory.
    registry = folder / f"{component}.sha1"
    if not registry.exists():
        folder.mkdir(parents=True, exist_ok=True)
        registry.touch()
    download_files(files, tr("runtime_installing"), callback)
    check()
    for path in executables:
        path.chmod(path.stat().st_mode | 0o111)
    for link, target in links.items():
        if not (link.parent / target).resolve().is_relative_to(root_path):
            raise ValueError(tr("runtime_bad_url"))
        if not link.is_symlink() and not link.exists():
            link.parent.mkdir(parents=True, exist_ok=True)
            link.symlink_to(target, target_is_directory=(link.parent / target).is_dir())

    # Keep the on-disk format understood by Minecraft Launcher and MLL.
    with atomic_file(registry) as index:
        for path, spec in files.items():
            check()
            name = path.relative_to(base).as_posix()
            index.write(f"{name} /#// {spec['sha1']} {path.stat().st_ctime_ns}\n".encode())
    with atomic_file(folder / ".version") as version:
        version.write(release["version"]["name"].encode())
