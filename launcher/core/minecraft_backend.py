"""Local Minecraft catalog, installation checks and launch arguments."""

from __future__ import annotations

import hashlib
import json
import re
import uuid
from collections.abc import Callable
from datetime import UTC, datetime
from pathlib import Path
from typing import Any
from zipfile import BadZipFile, ZipFile
from zlib import crc32

import minecraft_launcher_lib as minecraft
from minecraft_launcher_lib._helper import (
    get_library_path,
    inherit_json,
    parse_rule_list,
)

from launcher.auth import ely_auth
from launcher.auth.ely_runtime import ensure_agent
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

_CATALOG = "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json"
_INVALID_LOCAL = (
    OSError, ValueError, TypeError, KeyError, IndexError, AttributeError, BadZipFile, RecursionError, re.error,
)
_UNKNOWN_DATE = datetime.min.replace(tzinfo=UTC)


def _release_time(value: str) -> datetime:
    try:
        date = datetime.fromisoformat(value)
    except (ValueError, TypeError):
        return _UNKNOWN_DATE
    return date if date.tzinfo else date.replace(tzinfo=UTC)


def _valid_id(version: str) -> bool:
    return (
        isinstance(version, str) and bool(version.strip()) and version not in (".", "..")
        and not any(c in version for c in "/\\:\0")
    )


def _valid_rules(rules: Any) -> bool:
    if not isinstance(rules, list):
        return False
    for rule in rules:
        if not isinstance(rule, dict) or rule.get("action") not in ("allow", "disallow"):
            return False
        os_rule, features = rule.get("os", {}), rule.get("features", {})
        if not isinstance(os_rule, dict) or not all(isinstance(v, str) for v in os_rule.values()):
            return False
        if not isinstance(features, dict) or not all(isinstance(v, bool) for v in features.values()):
            return False
        if "version" in os_rule:
            try:
                re.compile(os_rule["version"])
            except (re.error, OverflowError):
                return False
    return True


def valid_arguments(data: Spec, *, inherited: bool = False) -> bool:
    """Validate both command formats, including conditional arguments used by loader profiles."""
    legacy = "minecraftArguments" in data
    if legacy and (not isinstance(data["minecraftArguments"], str) or not data["minecraftArguments"].strip()):
        return False
    args = data.get("arguments", {})
    if not isinstance(args, dict) or not (inherited or legacy or "game" in args):
        return False
    for group in ("game", "jvm"):
        values = args.get(group, [])
        if not isinstance(values, list):
            return False
        for item in values:
            if isinstance(item, str):
                continue
            if not isinstance(item, dict):
                return False
            if not all(_valid_rules(item.get(key, [])) for key in ("rules", "compatibilityRules")):
                return False
            value = item.get("value")
            if not isinstance(value, str) and not (isinstance(value, list) and all(isinstance(v, str) for v in value)):
                return False
    return True


def library_files(
    root: Path, libraries: list[Spec], check: Callable[[], None],
) -> tuple[dict[Path, Spec], dict[Path, list[str]]]:
    """Resolve the current platform's classpath and native archives for game and loader profiles."""
    files, natives = {}, {}
    for library in libraries:
        check()
        rules = library.get("rules", [])
        if not _valid_rules(rules):
            raise ValueError(tr("loader_incompatible"))
        if not parse_rule_list(rules, {}):
            continue
        downloads = library.get("downloads", {})
        path = Path(get_library_path(library["name"], root))
        # Some native-only libraries publish classifiers without a plain JAR.
        if "artifact" in downloads or "classifiers" not in downloads:
            files[path] = downloads.get("artifact", {
                key: library[key] for key in ("sha1", "sha512", "size") if key in library
            })
        if "natives" in library and (native := minecraft.natives.get_natives(library)):
            spec = downloads.get("classifiers", {}).get(native, {})
            archive = root / "libraries" / spec["path"] if "path" in spec else path.with_stem(f"{path.stem}-{native}")
            files[archive] = spec
            natives[archive] = library.get("extract", {}).get("exclude", [])
    return files, natives


def _natives_ready(archive: Path, target: Path, excludes: list[str], repair: bool) -> bool:
    # Legacy versions require extracted native binaries. Modern versions use the classpath.
    with ZipFile(archive) as jar:
        for entry in jar.infolist():
            name = entry.filename
            if name.startswith(tuple(excludes)) or not name.endswith((".dll", ".so", ".jnilib", ".dylib")):
                continue
            binary = target / name
            if not binary.resolve().is_relative_to(target.resolve()):
                return False
            if binary.is_file() and binary.stat().st_size == entry.file_size and crc32(binary.read_bytes()) == entry.CRC:
                continue
            if not repair:
                return False
            with atomic_file(binary) as stream:
                stream.write(jar.read(entry))
    return True


class _Scan:
    """One read-only snapshot. Discard all results before repair or launch."""

    def __init__(self) -> None:
        self.files: dict[tuple, bool] = {}
        self.indexes: dict[Path, bool] = {}

    def matches(self, path: Path, spec: Spec) -> bool:
        key = path, spec.get("size"), spec.get("sha1"), spec.get("sha512")
        if key not in self.files:
            self.files[key] = matches(path, spec)
        return self.files[key]


class MinecraftBackend:
    def __init__(self, minecraft_dir: Path) -> None:
        self.minecraft_dir = minecraft_dir

    @staticmethod
    def _catalog(check: Callable[[], None] = noop) -> list[dict[str, Any]]:
        return json.loads(fetch_bytes({"url": _CATALOG}, check))["versions"]

    def versions(self, show_snapshots: bool) -> list[dict[str, Any]]:
        allowed = {"release", "snapshot"} if show_snapshots else {"release"}
        items = [
            {**item, "releaseTime": _release_time(item.get("releaseTime"))}
            for item in self._catalog()
            if isinstance(item, dict) and item.get("type") in allowed and _valid_id(item.get("id"))
        ]
        return sorted(items, key=lambda item: item["releaseTime"], reverse=True)

    def _manifest(self, version: str) -> dict[str, Any]:
        path = self.minecraft_dir / "versions" / version / f"{version}.json"
        data = json.loads(path.read_text(encoding="utf-8"))
        if data["id"] != version:
            raise ValueError(tr("version_id_mismatch"))
        if "inheritsFrom" in data:
            if not _valid_id(data["inheritsFrom"]):
                raise ValueError(tr("invalid_base_version"))
            data = inherit_json(data, self.minecraft_dir)
        return data

    def _ready(
        self, data: Spec, check: Callable[[], None], repair: Callbacks | None = None, *, scan: _Scan | None = None,
    ) -> bool:
        """Use the same platform-specific file list for read-only checks and explicit repairs."""
        base = self.minecraft_dir

        def complete(files: dict[Path, Spec], status: str) -> bool:
            if repair is not None:
                download_files(files, status, repair)
                return True
            verify = scan.matches if scan else matches
            for path, spec in files.items():
                check()
                if not verify(path, spec):
                    return False
            return True

        if not all(isinstance(data[key], str) and data[key] for key in ("mainClass", "type")):
            return False
        if not isinstance(data["libraries"], list):
            return False
        if not valid_arguments(data):
            return False

        jar = data.get("jar", data["id"])
        if not _valid_id(jar):
            return False
        files, natives = library_files(base, data["libraries"], check)

        if repair is not None:
            # Old releases may specify only Maven names rather than download URLs.
            libraries = (base / "libraries").resolve()
            for path, spec in files.items():
                relative = path.resolve().relative_to(libraries).as_posix()
                if not spec.get("url"):
                    files[path] = {**spec, "url": f"https://libraries.minecraft.net/{relative}"}

        files[base / "versions" / jar / f"{jar}.jar"] = data["downloads"]["client"]
        log_config = data.get("logging", {}).get("client", {}).get("file")
        if log_config:
            if not _valid_id(log_config["id"]):
                return False
            files[base / "assets" / "log_configs" / log_config["id"]] = log_config
        index = None
        if "assetIndex" in data or "assets" in data:
            if not _valid_id(data["assets"]):
                return False
            index = base / "assets" / "indexes" / f"{data['assets']}.json"
            files[index] = data["assetIndex"]

        if not complete(files, tr("download_game")):
            return False
        for archive, excludes in natives.items():
            check()
            folder = base / "versions" / data["id"] / "natives"
            if not _natives_ready(archive, folder, excludes, repair is not None):
                return False
        if index:
            if scan and index in scan.indexes:
                return scan.indexes[index]
            objects = json.loads(index.read_bytes())["objects"]
            assets = {}
            for item in objects.values():
                check()
                digest = item["hash"]
                if not re.fullmatch("[a-f0-9]{40}", digest):
                    return False
                key = f"{digest[:2]}/{digest}"
                assets[base / "assets" / "objects" / key] = {
                    "sha1": digest, "size": item["size"], "url": f"https://resources.download.minecraft.net/{key}",
                }
            ready = complete(assets, tr("download_assets"))
            if scan:
                scan.indexes[index] = ready
            return ready
        return True

    def _local_manifest(self, version: str) -> Spec:
        try:
            return self._manifest(version)
        except InterruptedError:
            raise
        except _INVALID_LOCAL:
            return {}

    def _verified(self, data: Spec, check: Callable[[], None], scan: _Scan | None = None) -> bool:
        try:
            return bool(data) and self._ready(data, check, scan=scan)
        except InterruptedError:
            raise
        except _INVALID_LOCAL:
            return False

    def scan_versions(
        self, preferred: str, publish: Callable[[list[Spec]], None], check: Callable[[], None] = noop,
    ) -> list[Spec]:
        """Publish a fast manifest list and prioritize the last choice before verifying all assets."""
        folder = self.minecraft_dir / "versions"
        if not folder.is_dir():
            return []
        entries, manifests = {}, {}
        for path in folder.iterdir():
            check()
            if not path.is_dir() or not _valid_id(path.name):
                continue
            data = manifests[path.name] = self._local_manifest(path.name)
            kind = data.get("type")
            entries[path.name] = {
                "id": path.name, "type": kind if isinstance(kind, str) else "release",
                "releaseTime": _release_time(data.get("releaseTime")),
                "installed": False, "broken": False, "checking": True,
            }
        order = sorted(entries, key=lambda v: entries[v]["releaseTime"], reverse=True)
        if not order:
            return []
        publish([entries[v] for v in order])
        scan = _Scan()
        for version in sorted(order, key=lambda v: v != preferred):
            check()
            ready = self._verified(manifests.pop(version), check, scan)
            # Already published dicts may still be waiting in Tk's queue.
            entry = entries[version].copy()
            del entry["checking"]
            entries[version] = {**entry, "installed": ready, "broken": not ready}
            if version == preferred:
                publish([entries[v] for v in order])
        return [entries[v] for v in order]

    def local_versions(self, check: Callable[[], None] = noop) -> list[Spec]:
        return self.scan_versions("", noop, check)

    def installed(self, version: str, check: Callable[[], None] | None = None) -> bool:
        if check:
            check()
        return _valid_id(version) and self._verified(self._local_manifest(version), check or noop)

    def _restore_manifest(self, version: str, check: Callable[[], None]) -> Spec:
        entry = next((item for item in self._catalog(check) if isinstance(item, dict) and item.get("id") == version), None)
        if entry is None:
            raise RuntimeError(tr("version_missing", version=version))
        target = self.minecraft_dir / "versions" / version / f"{version}.json"
        if not entry.get("sha1"):
            raise RuntimeError(tr("manifest_invalid", version=version))
        if matches(target, entry):
            return self._manifest(version)
        raw = fetch_bytes(entry, check)
        data = json.loads(raw)
        if data.get("id") != version:
            raise RuntimeError(tr("manifest_invalid", version=version))
        check()
        with atomic_file(target) as stream:
            stream.write(raw)
        return data

    def install(self, version: str, callback: Callbacks) -> None:
        if not _valid_id(version):
            raise ValueError(tr("invalid_version"))
        check = callback.get("checkCancelled", noop)
        if self.installed(version, check):
            return
        data = self._restore_manifest(version, check)
        if not self._ready(data, check, repair=callback):
            raise RuntimeError(tr("manifest_invalid", version=version))
        if not self.installed(version, check):
            raise RuntimeError(tr("game_incomplete", version=version))

    @staticmethod
    def offline_uuid(nickname: str) -> str:
        digest = hashlib.md5(f"OfflinePlayer:{nickname}".encode()).digest()
        return str(uuid.UUID(bytes=digest, version=3))

    def command(
        self, version: str, nickname: str, ram_mb: int, java_path: str,
        session: ely_auth.ElySession | None = None, game_dir: Path | None = None, *, native_version: str = "",
    ) -> list[str]:
        if not _valid_id(version):
            raise ValueError(tr("invalid_version"))
        jvm = [f"-Xmx{ram_mb}M"]
        if session is not None:
            agent = ensure_agent(self.minecraft_dir)
            jvm.insert(0, f"-javaagent:{agent}=https://authserver.ely.by/api/authlib-injector")
        options = {
            "username": session.username if session else nickname,
            "uuid": session.uuid if session else self.offline_uuid(nickname),
            "token": session.access_token if session else "0",
            "executablePath": java_path,
            "gameDirectory": str(game_dir or self.minecraft_dir),
            "jvmArguments": jvm,
            "launcherName": "FTX",
            "launcherVersion": "1.0",
        }
        if native_version and _valid_id(native_version):
            options["nativesDirectory"] = str(self.minecraft_dir / "versions" / native_version / "natives")
        command = minecraft.command.get_minecraft_command(version, str(self.minecraft_dir), options)
        if session is not None:
            if "--accessToken" not in command or "--uuid" not in command:
                raise RuntimeError(tr("ely_unsupported"))
            if "--userType" in command:
                command[command.index("--userType") + 1] = "mojang"
        # Neither offline profiles nor Ely.by provide the Xbox identifiers
        # left as literal placeholders by minecraft-launcher-lib 8.
        for flag in ("--xuid", "--clientId"):
            if flag in command:
                index = command.index(flag)
                del command[index:index + 2]
        return command
