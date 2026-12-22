"""Execute a snapshot of a user's choice without accessing Tk or mutable UI state."""
from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

from launcher.auth import ely_auth
from launcher.core.java_manager import JavaManager
from launcher.core.launch_tasks import IncompleteInstall, Progress
from launcher.core.minecraft_backend import MinecraftBackend
from launcher.core.modpacks import Pack, PackStore
from launcher.core.version_catalog import LaunchAction
from launcher.downloads.loaders import PackRuntime, prepare_pack
from launcher.i18n import tr


@dataclass(frozen=True)
class LaunchRequest:
    action: LaunchAction
    version: str
    folder: Path
    pack: Pack | None
    java_path: str
    nickname: str
    ram_mb: int
    session: ely_auth.ElySession | None


class LaunchService:
    def __init__(self, backend: MinecraftBackend, java: JavaManager, packs: PackStore,
                 run: Callable[[list[str], Path, Callable[[], None]], None]):
        self.backend = backend
        self.java = java
        self.packs = packs
        self.run = run

    def _verify_pack(self, request: LaunchRequest, task: Progress, *, check_mods: bool) -> None:
        # The user may have copied, removed or changed a profile since the scan.
        entries = self.packs.entries(check_mods=check_mods, selected=request.folder, check=task.check)
        matches = [entry for entry in entries if entry["id"] == request.version]
        if (len(matches) != 1 or matches[0]["folder"] != request.folder
                or matches[0].get("pack") != request.pack):
            raise IncompleteInstall(tr("pack_conflict_changed"))
        if check_mods and matches[0].get("issue"):
            raise IncompleteInstall(tr("repair_needed"))

    def execute(self, request: LaunchRequest, task: Progress,
                on_session: Callable[[ely_auth.ElySession], None], on_start: Callable[[], None]) -> None:
        action, version, pack = request.action, request.version, request.pack
        task.check()
        if action in (LaunchAction.DOWNLOAD, LaunchAction.REPAIR, LaunchAction.PREPARE_PACK,
                      LaunchAction.INSTALL_JAVA):
            if pack:
                self._verify_pack(request, task, check_mods=False)
                self.packs.repair_mods(request.folder, task)
                prepare_pack(pack, self.packs.runtime, request.java_path, task)
            else:
                if action != LaunchAction.INSTALL_JAVA:
                    self.backend.install(version, task.callbacks())
                task.maximum(0)
                task.status(tr("checking_java"))
                self.java.ensure_for_version(version, request.java_path, task.callbacks())
            # A preparation click must never start a process.
            return
        if action != LaunchAction.PLAY:
            raise ValueError(tr("invalid_version"))

        task.status(tr("checking_game"))
        if pack:
            self._verify_pack(request, task, check_mods=True)
            local = PackRuntime(self.packs.runtime, request.java_path).local(pack, task.check)
            if not local:
                raise IncompleteInstall(tr("pack_not_ready"))
            backend, target, java_path = local
        else:
            backend, target = self.backend, version
            if not backend.installed(version, task.check):
                raise IncompleteInstall(tr("repair_needed"))
            task.check()
            task.status(tr("checking_java"))
            candidate = self.java.best_for_version(version, request.java_path, check=task.check)
            if not candidate:
                raise IncompleteInstall(tr("java_not_found"))
            java_path = candidate["path"]

        task.check()
        active = None
        if request.session:
            task.status(tr("ely_checking"))
            active = ely_auth.refresh(request.session)
            on_session(active)
            task.check()
            task.status(tr("ely_preparing"))

        options = {"native_version": pack.game} if pack and pack.loader in ("fabric", "quilt") else {}
        command = backend.command(target, request.nickname, request.ram_mb, java_path, active,
                                  request.folder, **options)
        if pack:
            # Never recreate a vanished world directory as an empty game.
            self._verify_pack(request, task, check_mods=False)
        else:
            request.folder.mkdir(parents=True, exist_ok=True)
        task.begin_launch()
        self.run(command, request.folder, on_start)
