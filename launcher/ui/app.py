from __future__ import annotations

import logging
import os
import queue
import subprocess
import sys
import threading
from collections.abc import Callable
from logging.handlers import RotatingFileHandler
from pathlib import Path
from tkinter import messagebox
from typing import Any

import customtkinter as ctk
import requests

from launcher.auth import ely_auth
from launcher.auth.ely_store import SessionStore
from launcher.core.catalog_service import CatalogService
from launcher.core.config_manager import ConfigManager
from launcher.core.java_manager import JavaManager
from launcher.core.launch_service import LaunchRequest, LaunchService
from launcher.core.launch_tasks import (
    Cancelled,
    GameExit,
    IncompleteInstall,
    Progress,
    run_game,
)
from launcher.core.minecraft_backend import MinecraftBackend
from launcher.core.modpacks import PackStore
from launcher.core.version_catalog import LaunchAction, VersionCatalog
from launcher.i18n import set_language, tr
from launcher.paths import APP_DIR, MINECRAFT_DIR, MODPACKS_DIR
from launcher.ui.launcher_settings import SettingsModal
from launcher.ui.launcher_theme import _set_windows_app_id
from launcher.ui.main_window import MainWindow
from launcher.ui.pack_dialog import PackDialog
from launcher.ui.profile_dialog import ask_profile

log = logging.getLogger("ftx")


class LauncherApp(MainWindow):
    """All widget access stays on the Tk event thread."""

    def __init__(self) -> None:
        _set_windows_app_id()
        super().__init__()
        self.config_manager = ConfigManager()
        self.config_data = self.config_manager.load()
        self._session_only = False
        set_language(self.config_data["language"])
        self.session_store = SessionStore()
        self.ely_session = None
        warnings = [self.config_manager.warning] if self.config_manager.warning else []
        try:
            self.ely_session = self.session_store.load()
        except OSError:
            warnings.append(tr("ely_restore_failed"))
        self.remember_ely = self.ely_session is not None
        self.backend = MinecraftBackend(MINECRAFT_DIR)
        self.java_manager = JavaManager(MINECRAFT_DIR)
        self.pack_store = PackStore(MODPACKS_DIR)
        self.scanner = CatalogService(self.backend, self.java_manager, self.pack_store, self.post,
                                      self._catalog_loaded, self._migration_warning)
        self.launcher = LaunchService(self.backend, self.java_manager, self.pack_store, run_game)
        self.pack_window: PackDialog | None = None
        self.catalog = VersionCatalog()
        self.selected_version = ""
        self.settings_window: SettingsModal | None = None
        self._queue: queue.SimpleQueue = queue.SimpleQueue()
        self._task: Progress | None = None
        self._closing = False
        self._destroyed = False
        self._running = False
        self._build_ui(self.select_version, self.open_pack, self.start_game_action, self.open_settings)
        self._show_account()
        self.bind("<F5>", lambda _: self._refresh())
        self.protocol("WM_DELETE_WINDOW", self._close)
        self.after(30, self._drain_queue)
        self._load_versions_async()
        if warnings:
            self.after_idle(lambda: messagebox.showwarning("FTX", "\n".join(warnings), parent=self))

    def post(self, callback: Callable[..., Any], *args: Any) -> None:
        self._queue.put((callback, args))

    def _drain_queue(self) -> None:
        try:
            while not self._destroyed:
                callback, args = self._queue.get_nowait()
                callback(*args)
        except queue.Empty:
            pass
        finally:
            if not self._destroyed:
                self.after(30, self._drain_queue)

    def destroy(self) -> None:
        self.scanner.close()
        self._destroyed = True
        # Tk deletes the callbacks on window teardown, but pending timers
        # (including CustomTkinter's DPI tracker) can still fire during update().
        for timer in self.tk.splitlist(self.tk.call("after", "info")):
            self.tk.call("after", "cancel", timer)
        super().destroy()

    def _close(self) -> None:
        if self.pack_window:
            self.pack_window.close()
            if self.pack_window:
                return
        if self._task and not self._running:
            self._closing = True
            self._cancel()
            return
        self.destroy()

    @property
    def ely_active(self) -> bool:
        return self.config_data["account_mode"] == "ely"

    def _show_account(self) -> None:
        text = f'{tr("offline")}  ·  {self.config_data["nickname"]}'
        if self.ely_active:
            name = self.ely_session.username if self.ely_session else tr("sign_in_needed")
            text = f"Ely.by  ·  {name}"
        self.account_label.configure(text=text)

    def _dialog_parent(self) -> ctk.CTk | ctk.CTkToplevel:
        if self.settings_window and self.settings_window.winfo_exists():
            return self.settings_window
        return self

    def _migration_warning(self) -> None:
        messagebox.showwarning("FTX", tr("migration_failed"), parent=self._dialog_parent())

    def _recover_settings(self, *, explicit: bool = False) -> bool:
        if not self.config_manager.unreadable or (self._session_only and not explicit):
            return True
        values = self.config_manager.load()
        if self.config_manager.unreadable:
            if messagebox.askyesno(tr("retry_settings"), tr("session_settings"), parent=self._dialog_parent()):
                self._session_only = True
                return True
            return False
        self._session_only = False
        self.config_data = values
        self._update_language()
        self._show_account()
        return True

    def _refresh(self) -> None:
        if not self._task and self._recover_settings(explicit=True):
            self._load_versions_async()

    def _save_config(self, values: dict[str, Any]) -> bool:
        if not self._recover_settings():
            return False
        if self._session_only:
            self.config_data = self.config_manager.apply_changes(self.config_data, values)
            return True
        try:
            self.config_data = self.config_manager.save(values)
        except (OSError, ValueError) as error:
            log.warning("Preferences write failed: %s", type(error).__name__)
            messagebox.showerror("FTX", tr("settings_save_failed", path=self.config_manager.path),
                                 parent=self._dialog_parent())
            return False
        return True

    def _set_session(self, session: ely_auth.ElySession) -> None:
        self.ely_session = session
        if self.remember_ely:
            try:
                self.session_store.save(session)
            except OSError:
                self.remember_ely = False
                messagebox.showwarning(
                    "FTX", tr("ely_save_failed"),
                    parent=self._dialog_parent(),
                )
        self._show_account()

    def _update_language(self) -> None:
        set_language(self.config_data["language"])
        self.dropdown.refresh_language()
        self.pack_hint.configure(text=tr("pack_add_hint"))
        if self.catalog.reading:
            self.version_button.configure(text=tr("versions_loading"))
            self.play_button.configure(text=tr("checking"))

    def save_settings(self, values: dict[str, Any]) -> bool:
        before = self.config_data["java_path"]
        if not self._save_config(values):
            return False
        self._update_language()
        self._show_account()
        if self.config_data["java_path"] != before:
            self._load_versions_async()
        else:
            self._render_catalog()
        return True

    def sign_in(self, session: ely_auth.ElySession, remember: bool) -> bool:
        if not self._save_config({"account_mode": "ely"}):
            return False
        self.remember_ely = remember
        self._set_session(session)
        self._render_catalog()
        return True

    def sign_out(self) -> bool:
        previous = self.config_data["account_mode"]
        if not self._save_config({"account_mode": "offline"}):
            return False
        try:
            self.session_store.clear()
        except OSError:
            self._save_config({"account_mode": previous})
            messagebox.showerror("FTX", tr("ely_delete_failed"), parent=self._dialog_parent())
            return False
        if self.ely_session:
            self.revoke_session(self.ely_session)
        self.ely_session = None
        self.remember_ely = False
        self._show_account()
        self._render_catalog()
        return True

    def revoke_session(self, session: ely_auth.ElySession) -> None:
        def worker() -> None:
            try:
                ely_auth.invalidate(session)
            except ely_auth.ElyError:
                self.post(self._show_revoke_warning)

        threading.Thread(target=worker, daemon=True, name="ftx-ely-logout").start()

    def _show_revoke_warning(self) -> None:
        messagebox.showwarning("FTX", tr("ely_revoke_failed"),
                               parent=self._dialog_parent())

    def open_settings(self) -> None:
        if self._task or not self._recover_settings():
            return
        if self.settings_window and self.settings_window.winfo_exists():
            self.settings_window.focus_force()
        else:
            self.dropdown.close()
            self.settings_window = SettingsModal(self)

    def open_pack(self) -> None:
        self._pack_hint(False)
        if self._task:
            return
        if self.pack_window:
            self.pack_window.focus_force()
            return
        self.dropdown.close()
        self.pack_window = PackDialog(self)

    def pack_created(self, version: str) -> None:
        # A newly created profile still needs runtime preparation.
        if self._save_config({"last_version": version, "show_installed_only": False}):
            self.selected_version = version
        self._load_versions_async()

    def _load_versions_async(self) -> None:
        if self._task:
            return
        self.dropdown.close()
        self.catalog = VersionCatalog()
        self.version_button.configure(text=tr("versions_loading"), image=None, state="disabled", require_redraw=True)
        self.play_button.configure(text=tr("checking"), state="disabled")
        self.status_label.grid_remove()
        self.scanner.refresh(self.catalog, self.config_data["last_version"], self.config_data["java_path"])

    def _catalog_loaded(
        self, catalog: VersionCatalog, local: bool, entries: list[dict[str, Any]], failed: bool
    ) -> None:
        if catalog is not self.catalog:
            return
        if local:
            catalog.set_local(entries, failed)
        else:
            catalog.set_remote(entries, failed)
        self._render_catalog()
        if self.pack_window:
            self.pack_window.update_games()

    def _render_catalog(self) -> None:
        if self._task or self.catalog.reading:
            return
        installed_only = self.config_data["show_installed_only"]
        items = self.catalog.items(self.config_data["show_snapshots"], installed_only)
        empty = self.catalog.empty_text(installed_only)
        previous = self.selected_version
        choice = self.catalog.choice(items, self.config_data["last_version"], previous, installed_only,
                                     self.ely_active and not self.ely_session)
        self.selected_version = choice.version
        self.dropdown.set_items(items, {item["id"] for item in items if item.get("installed")}, empty,
                                selected_id=choice.version)
        self._action = choice.action
        if previous != self.selected_version and self.settings_window and self.settings_window.winfo_exists():
            self.settings_window.refresh_java()

        self._display_choice(choice, self.catalog.local.get(choice.version, {}),
                             bool(items), empty, self._session_only)

    def select_version(self, version: str) -> None:
        if self._task or self.catalog.reading:
            return
        entry = self.catalog.local.get(version, {})
        if entry.get("issue") in ("invalid", "duplicate") or self._save_config({"last_version": version}):
            self.selected_version = version
            self._render_catalog()

    def _resolve_copy(self, entry: dict[str, Any]) -> None:
        folder = entry["folder"]
        copies = self.catalog.conflicts[entry["original_id"]]
        prompt = tr("pack_copy_prompt", folders="\n".join(str(e["folder"].parent) for e in copies),
                    name=folder.parent.name)
        if not messagebox.askyesno("FTX", prompt, parent=self):
            return
        try:
            uid = self.pack_store.reassign_id(folder)
        except (OSError, ValueError) as error:
            self._show_error(error, False)
            self._load_versions_async()
        else:
            self.pack_created(uid)

    def choose_profile(self) -> bool:
        version = self.selected_version
        if not version or self._task or self.catalog.reading:
            return False
        if self.catalog.local.get(version, {}).get("pack"):
            ask_profile(self._dialog_parent(), None)
            return True
        separate = ask_profile(self._dialog_parent(), version)
        if separate is None:
            return False
        profiles = {version: "separate" if separate else "shared"}
        return self._save_config({"profiles": profiles})

    def _game_folder(self, version: str, mode: str | None = None) -> Path:
        entry = self.catalog.local.get(version, {})
        if entry.get("type") == "pack":
            return entry["folder"]
        if (mode or self.config_data["profiles"].get(version)) == "separate":
            return MINECRAFT_DIR / "profiles" / version
        return MINECRAFT_DIR

    def _open_path(self, path: Path, *, create: bool = False) -> None:
        try:
            if create:
                path.mkdir(parents=True, exist_ok=True)
            if os.name == "nt":
                os.startfile(path)
            else:
                subprocess.Popen(["open" if sys.platform == "darwin" else "xdg-open", str(path)])
        except OSError as error:
            messagebox.showerror("FTX", tr("open_failed", file=path.name, error=error), parent=self._dialog_parent())

    def start_game_action(self) -> None:
        if self._task:
            self._cancel()
            return
        if self.catalog.reading:
            return
        version, action = self.selected_version, self._action
        if self.config_manager.unreadable and not self._session_only:
            if not self._recover_settings():
                return
            self._render_catalog()
            if (version, action) != (self.selected_version, self._action):
                return  # Recovered preferences changed the target. Require a new click.
        if action == LaunchAction.SHOW_ALL:
            self.save_settings({"show_installed_only": False})
            return
        if action == LaunchAction.CHOOSE:
            self.dropdown.open()
            return
        if action == LaunchAction.RETRY:
            self._load_versions_async()
            return
        if not version or action == LaunchAction.CHECK:
            return
        entry = self.catalog.local.get(version, {})
        if action == LaunchAction.OPEN_FOLDER:
            self._open_path(entry["folder"].parent)
            return
        if action == LaunchAction.RESOLVE:
            self._resolve_copy(entry)
            return
        if action in (LaunchAction.SIGN_IN, LaunchAction.CONFIGURE_JAVA):
            self.open_settings()
            if self.settings_window:
                if action == LaunchAction.SIGN_IN:
                    self.settings_window.open_login()
                else:
                    self.settings_window._show_tab(tr("game_tab"))
            return

        pack = entry.get("pack")
        playing = action == LaunchAction.PLAY
        if playing and not pack and version not in self.config_data["profiles"] and not self.choose_profile():
            return
        if self.config_data["last_version"] != version and not self._save_config({"last_version": version}):
            return
        session = self.ely_session if self.ely_active else None
        if playing and not session:
            if self.ely_active:
                self.open_settings()
                return
            try:
                ConfigManager.validate_nickname(self.config_data["nickname"])
            except ValueError as error:
                messagebox.showerror("FTX", str(error), parent=self)
                self.open_settings()
                return
        config = self.config_data
        request = LaunchRequest(action, version, self._game_folder(version), pack, config["java_path"],
                                config["nickname"], config["ram_mb"], session)
        task = self._task = Progress()
        self.dropdown.close()
        self.version_button.configure(state="disabled")
        self.settings_button.configure(state="disabled")
        self.pack_button.configure(state="disabled")
        self.play_button.configure(text=tr("cancel"), state="normal")
        self.progress.grid()
        self.status_label.grid()
        self._render_progress(task)

        def worker() -> None:
            try:
                self.launcher.execute(request, task, lambda value: self.post(self._set_session, value),
                                      lambda: self.post(self._game_started))
            except Exception as error:
                self.post(self._finished, task, playing, error)
            else:
                self.post(self._finished, task, playing, None)

        threading.Thread(target=worker, daemon=True, name="ftx-game").start()

    def _render_progress(self, task: Progress) -> None:
        if self._task is task and not self._running:
            text, percent = task.snapshot()
            self.progress.set(percent / 100)
            self.status_label.configure(text=text)
            self.after(100, self._render_progress, task)

    def _cancel(self) -> None:
        if self._task and self._task.cancel():
            self.play_button.configure(text=tr("cancelling"), state="disabled")

    def _game_started(self) -> None:
        if self._closing:
            self.destroy()
            return
        self._running = True
        self.play_button.configure(text=tr("game_running"), state="disabled")
        self.status_label.configure(text=tr("minecraft_running"))
        self.iconify()

    def _finished(self, task: Progress, playing: bool, error: Exception | None) -> None:
        if self._task is not task:
            return
        self._task = None
        if self._closing:
            self.destroy()
            return
        if self._running:
            self._running = False
            self.deiconify()
        self.progress.grid_remove()
        self.status_label.grid_remove()
        self.settings_button.configure(state="normal")
        self.pack_button.configure(state="normal")
        if isinstance(error, ely_auth.SessionExpired):
            self.ely_session = None
            self.remember_ely = False
            self._show_account()
            try:
                self.session_store.clear()
            except OSError:
                messagebox.showwarning("FTX", tr("ely_expired_delete_failed"), parent=self)
        if not playing or isinstance(error, IncompleteInstall):
            self._load_versions_async()
        else:
            self._render_catalog()
        if error and not isinstance(error, Cancelled):
            self._show_error(error, playing)

    def _show_error(self, error: Exception, playing: bool) -> None:
        stage = tr("stage_launch") if playing else tr("stage_download")
        # Do not log launch arguments, credentials or arbitrary server replies.
        log.error("Minecraft %s: %s (%s)", self.selected_version, stage, type(error).__name__)
        if isinstance(error, GameExit):
            log.error("%s", error)
            if error.log:
                if messagebox.askyesno("FTX", tr("open_log", error=error), parent=self):
                    self._open_path(error.log)
                return
            text = str(error)
        elif isinstance(error, requests.RequestException):
            text = tr("network_error")
        elif isinstance(error, (ely_auth.ElyError, ValueError, RuntimeError, IncompleteInstall)):
            text = str(error)
        elif isinstance(error, OSError):
            text = tr("file_access_error", reason=error.strerror or tr("check_game_folder"))
        else:
            text = tr("operation_failed", stage=stage, kind=type(error).__name__)
        messagebox.showerror("FTX", text, parent=self)


def main() -> None:
    handler = RotatingFileHandler(APP_DIR / "ftx.log", maxBytes=512_000, backupCount=2,
                                  encoding="utf-8", delay=True)
    handler.setFormatter(logging.Formatter("%(asctime)s %(levelname)s %(message)s"))
    log.addHandler(handler)
    app = LauncherApp()
    app.mainloop()
