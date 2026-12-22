"""Named FTX instances and transactional import of Modrinth client packs."""
from __future__ import annotations

import hashlib
import json
import os
import re
import stat
import unicodedata
from collections.abc import Callable
from dataclasses import asdict, dataclass
from pathlib import Path
from tempfile import TemporaryDirectory, TemporaryFile
from typing import BinaryIO
from urllib.parse import urlsplit
from uuid import NAMESPACE_URL, uuid4, uuid5
from zipfile import BadZipFile, ZipFile

from launcher.core.file_storage import atomic_file, directory_lock
from launcher.core.launch_tasks import Progress
from launcher.downloads.downloads import download_files, matches, noop
from launcher.i18n import tr

LOADERS = {"vanilla": "Vanilla", "fabric": "Fabric", "neoforge": "NeoForge", "forge": "Forge", "quilt": "Quilt"}
DEPENDENCIES = {"fabric-loader": "fabric", "quilt-loader": "quilt", "forge": "forge", "neoforge": "neoforge"}
_HOSTS = {"cdn.modrinth.com", "github.com", "raw.githubusercontent.com", "gitlab.com"}
_MAX_CONTENT = 16 * 1024**3


def _version(value: str) -> bool:
    return isinstance(value, str) and bool(re.fullmatch(r"[0-9a-zA-Z][0-9a-zA-Z.+_~-]{0,95}", value))


@dataclass(frozen=True)
class Pack:
    name: str
    game: str
    loader: str = "vanilla"
    version: str = ""

    def __post_init__(self) -> None:
        if not isinstance(self.name, str) or not self.name.strip() or not self.name.isprintable() or len(self.name) > 80:
            raise ValueError(tr("pack_invalid_name"))
        if not _version(self.game):
            raise ValueError(tr("choose_game_version"))
        if (not isinstance(self.loader, str) or self.loader not in LOADERS or not isinstance(self.version, str)
                or (self.loader != "vanilla" and not _version(self.version))):
            raise ValueError(tr("choose_loader_version"))
        if self.loader == "vanilla" and self.version:
            raise ValueError(tr("vanilla_no_loader"))

    @property
    def label(self) -> str:
        base = f"{LOADERS[self.loader]} {self.game}"
        return self.name if self.name.casefold() == base.casefold() else f"{self.name}  ·  {base}"


@dataclass(frozen=True)
class Archive:
    path: Path
    pack: Pack
    files: dict[Path, dict]
    optional: frozenset[Path]
    overrides: dict[Path, str]
    digest: str


def _relative(name: str) -> Path:
    if not isinstance(name, str):
        raise ValueError(tr("pack_bad_filename"))
    parts = name.replace("\\", "/").split("/")
    for part in parts:
        if (not part or part.endswith((" ", ".")) or (hasattr(os.path, "isreserved") and os.path.isreserved(part))
                or re.search(r'[<>:"|?*\x00-\x1f]', part)
                or re.fullmatch(r"(?i)(?:con|prn|aux|nul|com\d|lpt\d)(?:\..*)?", part)):
            raise ValueError(tr("pack_bad_path"))
    return Path(*parts)


def _file_spec(path: Path, size: int, hashes: dict, urls: list, *, local: bool = False) -> dict:
    """Validate the same download metadata on import and on later repair."""
    if type(size) is not int or size < 0 or not isinstance(hashes, dict) or not isinstance(urls, list):
        raise ValueError(tr("pack_file_invalid", file=path.name))
    sha1, sha512 = hashes.get("sha1", ""), hashes.get("sha512", "")
    if (not isinstance(sha1, str) or not isinstance(sha512, str) or not (sha1 or sha512)
            or (sha1 and not re.fullmatch("[a-fA-F0-9]{40}", sha1))
            or (sha512 and not re.fullmatch("[a-fA-F0-9]{128}", sha512))):
        raise ValueError(tr("pack_checksum", file=path.name))
    mirrors = []
    for url in urls:
        if not isinstance(url, str):
            continue
        parsed = urlsplit(url)
        if parsed.scheme == "https" and parsed.netloc.lower() in _HOSTS and url not in mirrors:
            mirrors.append(url)
            if len(mirrors) == 8:
                break
    if not mirrors and not local:
        raise ValueError(tr("pack_missing_source", file=path.name))
    spec = {"mirrors": mirrors, "size": size, "sha1": sha1.lower(), "sha512": sha512.lower()}
    if mirrors:
        spec["url"] = mirrors[0]
    return spec


def _parse(archive: ZipFile, source: Path, digest: str) -> Archive:
    index = archive.getinfo("modrinth.index.json")
    if index.file_size > 16 * 1024**2 or len(archive.infolist()) > 100_000:
        raise ValueError(tr("pack_index_large"))
    data = json.loads(archive.read(index).decode("utf-8-sig"))
    if data["formatVersion"] != 1 or data["game"] != "minecraft":
        raise ValueError(tr("pack_format"))
    deps = data["dependencies"]
    loaders = set(deps) - {"minecraft"}
    if len(loaders) > 1 or not loaders.issubset(DEPENDENCIES):
        raise ValueError(tr("pack_unsupported_loader"))
    key = next(iter(loaders), None)
    pack = Pack(data["name"].strip(), deps["minecraft"], DEPENDENCIES.get(key, "vanilla"), deps.get(key, ""))
    files, optional, overrides = {}, set(), {}
    total = 0
    if not isinstance(data["files"], list):
        raise ValueError(tr("pack_missing_files"))
    for item in data["files"]:
        env = item.get("env", {}).get("client", "required")
        if env == "unsupported":
            continue
        path = _relative(item["path"])
        if env == "optional":
            optional.add(path)
        if path in files:
            raise ValueError(tr("pack_file_invalid", file=path.name))
        files[path] = _file_spec(path, item["fileSize"], item["hashes"], item["downloads"])
        total += files[path]["size"]
    # A client override takes precedence regardless of the order of entries in the ZIP.
    for prefix in ("overrides/", "client-overrides/"):
        for entry in archive.infolist():
            if entry.is_dir() or not entry.filename.startswith(prefix):
                continue
            if stat.S_ISLNK(entry.external_attr >> 16) or entry.flag_bits & 1:
                raise ValueError(tr("pack_link_encrypted"))
            path = _relative(entry.filename[len(prefix):])
            total += entry.file_size
            overrides[path] = entry.filename
            files.pop(path, None)
            optional.discard(path)
    if total > _MAX_CONTENT:
        raise ValueError(tr("pack_too_large"))
    return Archive(source, pack, files, frozenset(optional), overrides, digest)


def _digest(source: BinaryIO, task: Progress | None, output: BinaryIO | None = None) -> str:
    digest = hashlib.sha512()
    while chunk := source.read(256 * 1024):
        if task:
            task.check()
        digest.update(chunk)
        if output is not None:
            output.write(chunk)
    return digest.hexdigest()


def read_mrpack(source: Path, task: Progress | None = None) -> Archive:
    if source.suffix.lower() != ".mrpack":
        raise ValueError(tr("pack_choose_file"))
    try:
        with source.open("rb") as stream:
            digest = _digest(stream, task)
            with ZipFile(stream) as archive:
                return _parse(archive, source, digest)
    except (BadZipFile, KeyError, TypeError, AttributeError, UnicodeError, json.JSONDecodeError, RecursionError) as exc:
        raise ValueError(tr("pack_read_failed")) from exc


def _mod(path: Path) -> bool:
    return len(path.parts) >= 2 and path.parts[0].casefold() == "mods" and path.suffix.lower() == ".jar"


def _copy(source: BinaryIO, game: Path, path: Path, task: Progress, managed: dict) -> None:
    target = game / path
    target.parent.mkdir(parents=True, exist_ok=True)
    with target.open("wb") as out:
        digest = _digest(source, task, out)
        if _mod(path):
            managed[path] = {"size": out.tell(), "sha512": digest, "mirrors": []}


def _import(archive: Archive, game: Path, task: Progress, optional: bool) -> dict:
    # Use the verified snapshot for extraction, even if the original changes during downloads.
    with TemporaryFile(dir=game.parent) as snapshot:
        with archive.path.open("rb") as source:
            digest = _digest(source, task, snapshot)
        if digest != archive.digest:
            raise ValueError(tr("pack_changed"))
        with ZipFile(snapshot) as opened:
            if _parse(opened, archive.path, digest) != archive:
                raise ValueError(tr("pack_changed"))
            files = {game / p: s for p, s in archive.files.items() if optional or p not in archive.optional}
            managed = {p: s for p, s in archive.files.items() if _mod(p) and p not in archive.optional}
            download_files(files, tr("pack_downloading"), task.callbacks())
            task.status(tr("pack_extracting"))
            task.maximum(len(archive.overrides))
            for i, (path, name) in enumerate(archive.overrides.items(), 1):
                task.check()
                with opened.open(name) as source:
                    _copy(source, game, path, task, managed)
                task.progress(i)
            return managed


_PACK_ID = re.compile("[a-f0-9]{32}")


def _folder_name(pack: Pack) -> str:
    name = unicodedata.normalize("NFC", pack.name)
    name = re.sub(r'[<>:"/\\|?*]+', "_", name).strip(" .")
    if not name or not name.strip("_"):
        name = f"{LOADERS[pack.loader]} {pack.game}"
    if (re.match(r"(?i)^(?:con|prn|aux|nul|conin\$|conout\$|com[\d¹²³]|lpt[\d¹²³]) *(?:\.|$)", name)
            or _PACK_ID.fullmatch(name)):
        name = "_" + name
    return name


def _write_pack(folder: Path, uid: str, pack: Pack, managed: dict[Path, dict]) -> None:
    data = {"id": uid, **asdict(pack)}
    if managed:
        data["managed_mods"] = {path.as_posix(): spec for path, spec in managed.items()}
    with atomic_file(folder / "pack.json") as stream:
        stream.write(json.dumps(data, ensure_ascii=False, indent=2).encode("utf-8"))


def _link(path: Path) -> bool:
    return path.is_symlink() or (hasattr(path, "is_junction") and path.is_junction())


def _read_pack(folder: Path) -> tuple[str, Pack, dict[Path, dict]]:
    file = folder / "pack.json"
    game = folder / "game"
    if _link(folder) or _link(file) or _link(game) or not game.is_dir() or not file.is_file():
        raise ValueError(tr("pack_invalid_metadata"))
    data = json.loads(file.read_bytes())
    if not isinstance(data, dict):
        raise ValueError(tr("pack_invalid_metadata"))
    uid = data.pop("id", folder.name)
    mods = data.pop("managed_mods", {})
    if not isinstance(uid, str) or not _PACK_ID.fullmatch(uid) or not isinstance(mods, dict):
        raise ValueError(tr("pack_invalid_metadata"))
    managed = {}
    total = 0
    for name, spec in mods.items():
        path = _relative(name)
        if not _mod(path) or path in managed or not isinstance(spec, dict):
            raise ValueError(tr("pack_invalid_metadata"))
        mirrors = spec.get("mirrors", [])
        managed[path] = _file_spec(path, spec.get("size"), spec, mirrors, local=not mirrors)
        total += managed[path]["size"]
        if total > _MAX_CONTENT:
            raise ValueError(tr("pack_too_large"))
    return uid, Pack(**data), managed


def _target(game: Path, path: Path) -> Path:
    """Only validated mod paths in this instance may be repaired, never linked folders."""
    target = game
    for part in path.parts:
        target = target / part
        if _link(target):
            raise ValueError(tr("pack_bad_path"))
    return target


class PackStore:
    def __init__(self, root: Path):
        self.root = root
        self.runtime = root / ".runtime"

    def _destination(self, pack: Pack) -> Path:
        base = _folder_name(pack)
        taken = {p.name.casefold() for p in self.root.iterdir()}
        name = base
        number = 2
        while name.casefold() in taken:
            name = f"{base} ({number})"
            number += 1
        return self.root / name

    def rename_legacy_folders(self) -> int:
        """Preserve the selected pack ID even if a locked directory needs a later retry."""
        failures = 0
        for entry in reversed(self.entries(check_mods=False)):
            folder = entry["folder"].parent
            if entry.get("issue") or not _PACK_ID.fullmatch(folder.name):
                continue
            try:
                with directory_lock(self.root):
                    uid, pack, managed = _read_pack(folder)
                    # Commit the old ID before renaming. Both layouts remain readable.
                    _write_pack(folder, uid, pack, managed)
                    folder.rename(self._destination(pack))
            except (OSError, TypeError, ValueError, RecursionError):
                failures += 1
        return failures

    def entries(self, *, check_mods: bool = True, selected: Path | None = None,
                check: Callable[[], None] = noop) -> list[dict]:
        """Keep damaged packs visible. Runtime readiness is checked by the launcher."""
        result = []
        by_id = {}
        by_label = {}
        if not self.root.exists():
            return result
        for folder in self.root.iterdir():
            check()
            if folder.name.startswith(".") or _link(folder) or not folder.is_dir():
                continue
            file = folder / "pack.json"
            game = folder / "game"
            if not (file.exists() or game.exists()):
                continue
            entry = {"type": "pack", "folder": game, "icon": folder / "icon.png", "installed": False}
            try:
                uid, pack, managed = _read_pack(folder)
                created = file.stat().st_mtime_ns
                if check_mods and (selected is None or selected == game):
                    for path, spec in managed.items():
                        check()
                        if not matches(_target(game, path), spec):
                            entry.update(issue="missing_mod", problem_mod=path.as_posix())
                            break
            except InterruptedError:
                raise
            except (OSError, TypeError, ValueError, RecursionError):
                key = uuid5(NAMESPACE_URL, folder.absolute().as_uri()).hex
                entry.update(id="pack:invalid:" + key, label=folder.name, created=0, issue="invalid")
            else:
                entry.update(id="pack:" + uid, label=pack.label, pack=pack, created=created)
                if uid in by_id:
                    by_id[uid]["issue"] = entry["issue"] = "duplicate"
                by_id[uid] = entry
                by_label.setdefault(pack.label.casefold(), []).append(entry)
            result.append(entry)
        # A copied folder often retains the same pack name and icon after its ID is fixed.
        for group in by_label.values():
            if len(group) > 1:
                for entry in group:
                    name = entry["folder"].parent.name
                    if name != entry["pack"].name:
                        entry["label"] = f"{name}  ·  {entry['label']}"
        return sorted(result, key=lambda item: item["created"], reverse=True)

    def reassign_id(self, folder: Path) -> str:
        """Give the selected duplicate a new ID, leaving all game files in place."""
        with directory_lock(self.root):
            item = next((e for e in self.entries(check_mods=False) if e["folder"] == folder), None)
            if item is None or item.get("issue") != "duplicate":
                raise ValueError(tr("pack_conflict_changed"))
            _, pack, managed = _read_pack(folder.parent)
            uid = uuid4().hex
            _write_pack(folder.parent, uid, pack, managed)
            return "pack:" + uid

    def repair_mods(self, folder: Path, task: Progress) -> None:
        """Download missing required JARs only. Local or modified files need a user decision."""
        task.check()
        if folder.name != "game" or folder.parent.parent != self.root or folder.parent.name.startswith("."):
            raise ValueError(tr("pack_invalid_metadata"))
        try:
            metadata = _read_pack(folder.parent)
        except (TypeError, ValueError, RecursionError) as exc:
            raise ValueError(tr("pack_invalid_metadata")) from exc
        managed = metadata[2]
        missing = {}
        for path, spec in managed.items():
            task.check()
            target = _target(folder, path)
            if matches(target, spec):
                continue
            if target.exists() or not spec["mirrors"]:
                raise ValueError(tr("pack_restore_mod", file=path.as_posix()))
            missing[path] = spec
        if not missing:
            return
        with TemporaryDirectory(prefix=".repair-", dir=self.root) as temp:
            staged = {Path(temp) / path: spec for path, spec in missing.items()}
            download_files(staged, tr("pack_downloading"), task.callbacks())
            with directory_lock(self.root):
                if _read_pack(folder.parent) != metadata:
                    raise ValueError(tr("pack_conflict_changed"))
                for path, spec in missing.items():
                    task.check()
                    target = _target(folder, path)
                    target.parent.mkdir(parents=True, exist_ok=True)
                    source = Path(temp) / path
                    try:
                        # A concurrent repair or manual change must never be overwritten.
                        if os.name == "nt":
                            source.rename(target)
                        else:
                            os.link(source, target)
                    except FileExistsError:
                        if not matches(target, spec):
                            raise ValueError(tr("pack_restore_mod", file=path.as_posix())) from None

    def _check_name(self, pack: Pack) -> None:
        for entry in self.entries(check_mods=False):
            if entry.get("pack") and entry["pack"].name.casefold() == pack.name.casefold():
                raise ValueError(tr("pack_exists"))

    def create(self, pack: Pack, icon: bytes, task: Progress, *, archive: Archive | None = None,
               optional: bool = True, mods: tuple[Path, ...] = ()) -> str:
        task.check()
        self._check_name(pack)
        if archive and (pack.game, pack.loader, pack.version) != (
            archive.pack.game, archive.pack.loader, archive.pack.version
        ):
            raise ValueError(tr("pack_mismatch"))
        if mods and pack.loader == "vanilla":
            raise ValueError(tr("mods_require_loader"))
        self.root.mkdir(parents=True, exist_ok=True)
        uid = uuid4().hex
        with TemporaryDirectory(prefix=".creating-", dir=self.root) as temp:
            folder = Path(temp) / uid
            game = folder / "game"
            (game / "mods").mkdir(parents=True)
            managed = _import(archive, game, task, optional) if archive else {}
            if mods:
                task.status(tr("mods_adding"))
                task.maximum(len(mods))
                for i, path in enumerate(mods, 1):
                    task.check()
                    relative = Path("mods") / _relative(path.name)
                    if path.suffix.lower() != ".jar" or (game / relative).exists():
                        raise ValueError(tr("mod_bad_file", file=path.name))
                    with path.open("rb") as source:
                        _copy(source, game, relative, task, managed)
                    task.progress(i)
            (folder / "icon.png").write_bytes(icon)
            _write_pack(folder, uid, pack, managed)
            with directory_lock(self.root):
                self._check_name(pack)
                task.check()
                folder.rename(self._destination(pack))
        return "pack:" + uid
