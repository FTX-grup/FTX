"""Separate process for the Forge and NeoForge client installers."""
import json
import sys
from pathlib import Path

from minecraft_launcher_lib.mod_loader import get_mod_loader
from minecraft_launcher_lib.mod_loader._neoforge import Neoforge

from launcher.core.file_storage import atomic_file
from launcher.core.modpacks import Pack
from launcher.i18n import tr


def install(loader: str, game: str, version: str, directory: str, java: str) -> None:
    Pack("FTX", game, loader, version)
    if loader == "forge":
        get_mod_loader(loader).install(game, directory, loader_version=version, java=java)
    elif loader == "neoforge":
        # The generic version check in MLL 8 maps all releases to 1.x, including 26.x.
        Neoforge().install(game, directory, {}, java, version)
    else:
        raise ValueError(tr("unknown_loader"))
    target = get_mod_loader(loader).get_installed_version(game, version)
    manifest = Path(directory) / "versions" / target / f"{target}.json"
    if not manifest.is_file():
        raise RuntimeError(tr("loader_no_profile"))
    data = json.loads(manifest.read_bytes())
    if data.get("id", target) != target or data.get("inheritsFrom", game) != game or not data.get("mainClass"):
        raise RuntimeError(tr("loader_mismatch"))
    changed = "id" not in data
    data["id"] = target
    if not data.get("jar") and not manifest.with_suffix(".jar").is_file():
        data["jar"] = game
        changed = True
    if changed:
        with atomic_file(manifest) as stream:
            stream.write(json.dumps(data).encode())


if __name__ == "__main__":
    install(*sys.argv[1:])
