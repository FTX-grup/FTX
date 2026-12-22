"""Settings and sign-in dialogs. Apply edits only after Save succeeds."""
from __future__ import annotations

import os
import threading
import webbrowser
from tkinter import Frame, StringVar, filedialog, messagebox
from typing import TYPE_CHECKING, Any

import customtkinter as ctk

from launcher.auth import ely_auth
from launcher.core.config_manager import ConfigManager
from launcher.core.java_manager import JavaManager
from launcher.i18n import LANGUAGES, tr
from launcher.ui.launcher_theme import COLORS, DialogScrollFrame, LauncherDialog, cancel_widget_timers, enable_keyboard

if TYPE_CHECKING:
    from launcher.core.java_manager import JavaCandidate
    from launcher.ui.app import LauncherApp


class ElyLoginPanel(ctk.CTkFrame):
    """Sign in inside the settings window, keeping its other edits intact."""

    def __init__(self, settings: SettingsModal) -> None:
        super().__init__(settings, fg_color="transparent")
        self.settings = settings
        self.pending = False
        self.needs_code = False
        heading = ctk.CTkFrame(self, fg_color="transparent")
        heading.pack(fill="x", pady=(0, 10))
        ctk.CTkLabel(
            heading, text=tr("ely_heading"), text_color=COLORS["text"],
            font=ctk.CTkFont(size=22, weight="bold"),
        ).pack(side="left")
        ctk.CTkButton(
            heading, text=tr("back"), width=70, fg_color="transparent", hover_color=COLORS["surface"],
            text_color=COLORS["muted"], command=settings.close_login,
        ).pack(side="right")
        footer = ctk.CTkFrame(self, fg_color="transparent")
        footer.pack(side="bottom", fill="x", pady=(8, 0))
        form = DialogScrollFrame(self, fg_color="transparent", corner_radius=0)
        ctk.CTkLabel(
            form, text=tr("ely_description") + "\n" + tr("login_immediate"),
            text_color=COLORS["muted"], justify="left", anchor="w",
        ).pack(fill="x", pady=(0, 14))

        self.login_text = StringVar(master=self)
        self.login = self._field(form, tr("ely_username"), textvariable=self.login_text)
        self.password = self._field(form, tr("password"), show="•")
        self.code_row = ctk.CTkFrame(form, fg_color="transparent")
        self.code = self._field(self.code_row, tr("auth_code"))
        self.options = ctk.CTkFrame(form, fg_color="transparent", height=1)
        self.options.pack(fill="x")
        self.remember = ctk.CTkCheckBox(
            self.options, text=tr("remember"), text_color=COLORS["text"],
            fg_color=COLORS["accent"], hover_color=COLORS["accent_hover"],
            checkbox_width=18, checkbox_height=18, border_width=2,
        )
        if settings.app.session_store.path is not None:
            self.remember.pack(anchor="w", pady=(6, 0))
        self.message = ctk.CTkLabel(
            self, text="", text_color="#FBAAAB", wraplength=378, anchor="w", justify="left", height=20,
        )
        self.message.pack(side="bottom", fill="x", pady=(8, 0))
        form.pack(fill="both", expand=True)
        ctk.CTkButton(
            footer, text=tr("register"), fg_color="transparent", hover_color=COLORS["surface"],
            text_color="#BCA6FA", width=140, height=38,
            command=lambda: webbrowser.open("https://account.ely.by/register"),
        ).pack(side="left")
        self.submit = ctk.CTkButton(
            footer, text=tr("sign_in"), width=128, height=38, command=self._sign_in,
            fg_color=COLORS["accent"], hover_color=COLORS["accent_hover"], text_color=COLORS["text"],
        )
        self.submit.pack(side="right")
        self.login.bind("<Return>", lambda _: self.password.focus_set())
        self.password.bind("<Return>", lambda _: self.code.focus_set() if self.needs_code else self._sign_in())
        self.code.bind("<Return>", lambda _: self._sign_in())
        self._login_trace = self.login_text.trace_add("write", self._login_changed)
        enable_keyboard(self)
        self.after_idle(self.login.focus_set)

    def destroy(self) -> None:
        cancel_widget_timers(self)
        self.login_text.trace_remove("write", self._login_trace)
        super().destroy()

    def _login_changed(self, *_args: str) -> None:
        if self.needs_code:
            self.needs_code = False
            self.code.delete(0, "end")
            self.code_row.pack_forget()
            self.message.configure(text="")

    @staticmethod
    def _field(parent: ctk.CTkFrame, text: str, **kwargs: Any) -> ctk.CTkEntry:
        ctk.CTkLabel(
            parent, text=text, height=20, text_color=COLORS["muted"], font=ctk.CTkFont(size=12),
        ).pack(anchor="w")
        entry = ctk.CTkEntry(
            parent, height=38, fg_color=COLORS["surface"], border_color=COLORS["border"],
            text_color=COLORS["text"], **kwargs,
        )
        entry.pack(fill="x", pady=(4, 10))
        return entry

    def _sign_in(self) -> None:
        if self.pending:
            return
        login, password, code = self.login.get().strip(), self.password.get(), self.code.get().strip()
        if not login or not password:
            self.message.configure(text=tr("credentials_missing"))
            return
        if self.needs_code and not code:
            self.message.configure(text=tr("code_missing"))
            self.code.focus_set()
            return
        self._pending(True)
        self.message.configure(text="")

        def worker() -> None:
            try:
                result = ely_auth.authenticate(login, password, code)
            except ely_auth.ElyError as error:
                result = error.with_traceback(None)
            except Exception:
                result = ely_auth.ElyError(tr("ely_login_failed"))
            self.settings.app.post(self._finished, result)

        threading.Thread(target=worker, daemon=True, name="ftx-ely-login").start()

    def _pending(self, pending: bool) -> None:
        self.pending = pending
        for widget in (self.login, self.password, self.code, self.remember, self.submit):
            widget.configure(state="disabled" if pending else "normal")
        self.submit.configure(text=tr("signing_in") if pending else tr("sign_in"))

    def _finished(self, result: ely_auth.ElySession | ely_auth.ElyError) -> None:
        if not self.winfo_exists():
            if isinstance(result, ely_auth.ElySession):
                self.settings.app.revoke_session(result)
            return
        self._pending(False)
        self.code.delete(0, "end")
        if isinstance(result, ely_auth.TwoFactorRequired):
            self.needs_code = True
            self.code_row.pack(fill="x", before=self.options)
            self.code.focus_set()
        if isinstance(result, ely_auth.ElyError):
            self.message.configure(text=str(result))
            return
        self.password.delete(0, "end")
        if not self.settings.app.sign_in(result, bool(self.remember.get())):
            self.settings.app.revoke_session(result)
            return
        self.settings.original["account_mode"] = "ely"
        self.settings.account_mode.set("Ely.by")
        self.settings.close_login()


class SettingsModal(LauncherDialog):
    """Minimal modal editor for the persisted launcher settings."""

    WINDOW_HEIGHT = 600

    def __init__(self, app: LauncherApp) -> None:
        super().__init__(app, tr("settings_title"))
        self.app = app
        config = app.config_data
        self.original = config.copy()
        self.profile_changes: dict[str, str] = {}
        self._java_request = 0
        self._validated_version: str | None = None
        self._java_error = ""
        self.java_path = config["java_path"] if config["java_mode"] == "manual" else ""

        self.login_panel: ElyLoginPanel | None = None
        self.general = ctk.CTkFrame(self, fg_color="transparent")
        self.general.pack(fill="both", expand=True)
        ctk.CTkLabel(
            self.general, text=tr("settings"), text_color=COLORS["text"],
            font=ctk.CTkFont(size=22, weight="bold"),
        ).pack(anchor="w", padx=28, pady=(22, 15))
        self.tabs = self._segmented(
            self.general, [tr("launcher_tab"), tr("game_tab")], width=384, height=36, command=self._show_tab,
        )
        self.tabs.pack(fill="x", padx=28, pady=(0, 21))

        footer = ctk.CTkFrame(self.general, fg_color="transparent")
        footer.pack(side="bottom", fill="x", padx=28, pady=18)
        self.save_button = ctk.CTkButton(
            footer, text=tr("save"), width=128, height=38,
            fg_color=COLORS["accent"], hover_color=COLORS["accent_hover"],
            text_color=COLORS["text"], command=self._save,
        )
        self.save_button.pack(side="right")
        ctk.CTkFrame(self.general, height=1, fg_color=COLORS["border"]).pack(side="bottom", fill="x")

        self.launcher_page = DialogScrollFrame(self.general, fg_color="transparent", corner_radius=0)
        self.game_page = DialogScrollFrame(self.general, fg_color="transparent", corner_radius=0)
        self._build_launcher_page()
        self._build_game_page()
        self._show_tab(tr("launcher_tab"))
        self.refresh_java()
        height = min(self.WINDOW_HEIGHT, int((self.winfo_screenheight() - 100) / self._get_window_scaling()))
        self._show_centered(440, height)

    @staticmethod
    def _segmented(parent, values: list[str], width: int, height: int = 32, command=None):
        return ctk.CTkSegmentedButton(
            parent, values=values, width=width, height=height, dynamic_resizing=False,
            fg_color=COLORS["surface"], selected_color=COLORS["accent"],
            selected_hover_color=COLORS["accent_hover"], unselected_color=COLORS["surface"],
            unselected_hover_color=COLORS["border"], text_color=COLORS["text"], command=command,
        )

    @staticmethod
    def _heading(parent, title: str) -> ctk.CTkFrame:
        row = ctk.CTkFrame(parent, fg_color="transparent")
        row.pack(fill="x")
        ctk.CTkLabel(row, text=title, height=22, text_color=COLORS["text"],
                     font=ctk.CTkFont(size=13, weight="bold")).pack(side="left")
        return row

    @staticmethod
    def _divider(parent) -> None:
        ctk.CTkFrame(parent, height=1, fg_color=COLORS["border"]).pack(fill="x", pady=17)

    def _show_tab(self, title: str) -> None:
        self.tabs.set(title)
        self.launcher_page.pack_forget()
        self.game_page.pack_forget()
        page = self.game_page if title == tr("game_tab") else self.launcher_page
        page.pack(fill="both", expand=True, padx=(28, 12))

    def _build_launcher_page(self) -> None:
        page = self.launcher_page
        config = self.app.config_data
        language = self._heading(page, tr("language"))
        self.language = self._segmented(language, list(LANGUAGES.values()), width=184)
        self.language.set(LANGUAGES[config["language"]])
        self.language.pack(side="right")
        self._divider(page)

        profile = self._heading(page, tr("profile"))
        self.account_mode = self._segmented(
            profile, [tr("offline"), "Ely.by"], width=184, command=self._show_profile,
        )
        self.account_mode.pack(side="right")
        self.account_mode.set("Ely.by" if self.app.ely_active else tr("offline"))
        self.profile_row = ctk.CTkFrame(page, fg_color="transparent")
        self.profile_row.pack(fill="x", pady=(10, 0))
        self.nickname_entry = ctk.CTkEntry(
            self.profile_row, height=38, placeholder_text=tr("nickname"),
            fg_color=COLORS["surface"], border_color=COLORS["border"], text_color=COLORS["text"],
        )
        self.nickname_entry.insert(0, config["nickname"])
        self.ely_row = ctk.CTkFrame(self.profile_row, fg_color="transparent")
        self.account_hint = ctk.CTkLabel(
            self.profile_row, text=tr("login_immediate"), text_color=COLORS["muted"], anchor="w", font=ctk.CTkFont(size=12),
        )
        self._show_profile(self.account_mode.get())
        self._divider(page)

        self._heading(page, tr("version_list"))

        def switch(text, value):
            widget = ctk.CTkSwitch(
                page, text=text, text_color=COLORS["text"], progress_color=COLORS["accent"],
                button_color=COLORS["text"], button_hover_color=COLORS["text"],
            )
            widget.pack(anchor="w", pady=(13, 0))
            if value:
                widget.select()
            return widget

        self.snapshots_switch = switch(tr("show_snapshots"), config["show_snapshots"])
        self.installed_only_switch = switch(tr("show_installed"), config["show_installed_only"])

    def _build_game_page(self) -> None:
        page = self.game_page
        limits = self.app.config_manager.ram
        ram_header = self._heading(page, tr("ram_allocated"))
        self.ram_value = ctk.CTkLabel(ram_header, text="", height=22,
                                      text_color=COLORS["text"], font=ctk.CTkFont(size=13))
        self.ram_value.pack(side="right")
        self.ram_auto_button = ctk.CTkButton(
            ram_header, text=tr("ram_auto") if limits.total_mb else tr("ram_reset"),
            width=92, height=28, corner_radius=8, border_width=1,
            command=lambda: self._set_ram(limits.default_mb, automatic=True),
        )
        self.ram_auto_button.pack(side="left", padx=(12, 0))
        fixed = limits.maximum_mb == limits.minimum_mb
        self.ram_slider = ctk.CTkSlider(
            page, from_=limits.minimum_mb, to=limits.maximum_mb + int(fixed),
            state="disabled" if fixed else "normal", command=self._ram_changed,
            progress_color=COLORS["accent"], button_color=COLORS["accent"], button_hover_color=COLORS["accent_hover"],
        )
        self.ram_slider.pack(fill="x", pady=(10, 0))
        if not fixed:
            Frame.configure(self.ram_slider, takefocus=True)
            Frame.bind(self.ram_slider, "<Left>", lambda _: self._ram_changed(self.ram_slider.get() - 512))
            Frame.bind(self.ram_slider, "<Right>", lambda _: self._ram_changed(self.ram_slider.get() + 512))
            Frame.bind(self.ram_slider, "<FocusIn>", lambda _: self.ram_slider.configure(button_color=COLORS["focus"]))
            Frame.bind(self.ram_slider, "<FocusOut>", lambda _: self.ram_slider.configure(button_color=COLORS["accent"]))
        self._set_ram(self.app.config_data["ram_mb"], automatic=self.app.config_data["ram_auto"])
        self._divider(page)

        java_row = self._heading(page, "Java")
        ctk.CTkButton(
            java_row, text=tr("browse"), width=86, height=32, fg_color="transparent",
            hover_color=COLORS["border"], text_color="#C4B5FD", command=self._browse_java,
        ).pack(side="right")
        ctk.CTkButton(
            java_row, text=tr("java_auto"), width=164, height=32,
            fg_color=COLORS["surface"], hover_color=COLORS["surface_hover"], border_width=1,
            border_color=COLORS["border"], text_color=COLORS["text"], command=lambda: self._check_java(""),
        ).pack(side="right", padx=(0, 6))
        self.java_info_label = ctk.CTkLabel(
            page, text=tr("java_search"), text_color=COLORS["muted"], anchor="w", justify="left",
            wraplength=378, font=ctk.CTkFont(size=12), height=38,
        )
        self.java_info_label.pack(fill="x", pady=(8, 0))
        self._divider(page)

        folder_row = self._heading(page, tr("game_folder"))
        self.folder_button = ctk.CTkButton(
            folder_row, text=tr("open_folder"), width=178, height=34,
            fg_color=COLORS["surface"], hover_color=COLORS["surface_hover"], border_width=1,
            border_color=COLORS["border"], text_color=COLORS["text"], command=self._open_folder,
        )
        self.folder_button.pack(side="right")
        self.folder_mode = self._segmented(
            page, [tr("profile_shared"), tr("profile_separate")], width=384, command=self._change_folder,
        )
        self.folder_path = ctk.CTkLabel(
            page, text="", text_color=COLORS["text"], anchor="w", justify="left",
            wraplength=378, font=ctk.CTkFont(size=12),
        )
        self.folder_path.pack(fill="x", pady=(8, 0))
        self.folder_hint = ctk.CTkLabel(
            page, text="", text_color=COLORS["muted"], anchor="w", justify="left",
            wraplength=378, font=ctk.CTkFont(size=12),
        )
        self.folder_hint.pack(fill="x", pady=(8, 0))

    def _change_folder(self, title: str) -> None:
        version = self.app.selected_version
        mode = "separate" if title == tr("profile_separate") else "shared"
        if mode == self.original["profiles"].get(version):
            self.profile_changes.pop(version, None)
        else:
            self.profile_changes[version] = mode
        self._refresh_folder()

    def _refresh_folder(self) -> None:
        version = self.app.selected_version
        entry = self.app.catalog.local.get(version, {})
        is_pack = entry.get("type") == "pack" or version.startswith("pack:")
        if not version or (is_pack and (not entry.get("pack") or not entry.get("folder"))):
            self.folder_mode.pack_forget()
            self.folder_target = None
            self.folder_button.configure(state="disabled")
            self.folder_path.configure(text="")
            hint = tr("pack_invalid_metadata") if entry.get("issue") == "invalid" else tr("profile_unavailable")
            self.folder_hint.configure(text=hint)
            return
        mode = self.profile_changes.get(version, self.original["profiles"].get(version))
        if is_pack:
            self.folder_mode.pack_forget()
        else:
            self.folder_mode.pack(fill="x", pady=(10, 0), before=self.folder_path)
            labels = {"shared": tr("profile_shared"), "separate": tr("profile_separate")}
            self.folder_mode.set(labels.get(mode, ""))
        self.folder_button.configure(state="normal")
        self.folder_target = self.app._game_folder(version, mode)
        self.folder_path.configure(text=str(self.folder_target))
        hint = tr("profile_hint") if mode else tr("profile_pending")
        self.folder_hint.configure(text=tr("pack_separate") if is_pack else hint)
        self.folder_create = not is_pack

    def _open_folder(self) -> None:
        if self.folder_target is not None:
            self.app._open_path(self.folder_target, create=self.folder_create)

    def _show_profile(self, mode: str) -> None:
        self.nickname_entry.pack_forget()
        self.ely_row.pack_forget()
        self.account_hint.pack_forget()
        if mode != "Ely.by":
            self.nickname_entry.pack(fill="x")
            return

        self.ely_row.pack(fill="x")
        self.account_hint.pack(fill="x")
        for widget in self.ely_row.winfo_children():
            widget.destroy()
        session = self.app.ely_session
        if session is None:
            ctk.CTkButton(
                self.ely_row, text=tr("use_ely"), height=38, fg_color=COLORS["surface"],
                border_width=1, border_color=COLORS["border"], hover_color=COLORS["border"],
                text_color=COLORS["text"], command=self.open_login,
            ).pack(fill="x")
            enable_keyboard(self.ely_row)
            return

        ctk.CTkLabel(
            self.ely_row, text=session.username, height=38, text_color=COLORS["text"],
            font=ctk.CTkFont(size=14, weight="bold"),
        ).pack(side="left")
        ctk.CTkButton(
            self.ely_row, text=tr("sign_out"), width=78, height=34, fg_color=COLORS["surface"],
            hover_color=COLORS["border"], text_color=COLORS["text"], command=self._sign_out,
        ).pack(side="right")
        ctk.CTkButton(
            self.ely_row, text=tr("skins"), width=82, height=34, fg_color="transparent",
            hover_color=COLORS["surface"], text_color="#BCA6FA",
            command=lambda: webbrowser.open("https://ely.by/skins"),
        ).pack(side="right", padx=8)
        enable_keyboard(self.ely_row)

    def open_login(self) -> None:
        if self.login_panel is None:
            self._show_tab(tr("launcher_tab"))
            self.general.pack_forget()
            self.login_panel = ElyLoginPanel(self)
            self.login_panel.pack(fill="both", expand=True, padx=28, pady=(24, 22))

    def close_login(self) -> None:
        if self.login_panel is not None:
            self.login_panel.destroy()
            self.login_panel = None
        self._show_profile(self.account_mode.get())
        self.general.pack(fill="both", expand=True)

    def _sign_out(self) -> None:
        if not self.app.sign_out():
            return
        self.original["account_mode"] = "offline"
        self.account_mode.set(tr("offline"))
        self._show_profile(tr("offline"))

    def _ram_changed(self, value: float) -> None:
        self._set_ram(self.app.config_manager.ram.clamp(round(value)), automatic=False)

    def _set_ram(self, ram: int, *, automatic: bool) -> None:
        total = self.app.config_manager.ram.total_mb
        self.ram_auto = automatic
        self.ram_slider.set(ram)
        self.ram_value.configure(text=tr("ram_value", ram=f"{ram} / {total}" if total else ram))
        self.ram_auto_button.configure(
            fg_color="#291B45" if automatic else COLORS["surface"],
            hover_color="#39255F" if automatic else COLORS["surface_hover"],
            border_color="#8B5CF6" if automatic else COLORS["border"],
            text_color="#C4B5FD" if automatic else COLORS["text"],
        )

    def _browse_java(self) -> None:
        names = ("javaw.exe", "java.exe") if os.name == "nt" else "java"
        filetypes = [("Java", names), (tr("all_files"), "*")]
        path = filedialog.askopenfilename(parent=self, title=tr("select_java"), filetypes=filetypes)
        if path:
            self._check_java(path)

    def refresh_java(self) -> None:
        self._refresh_folder()
        self._check_java(self.java_path)

    def _game_version(self) -> str:
        selected = self.app.selected_version
        if selected.startswith("pack:"):
            entry = self.app.catalog.local.get(selected, {})
            return entry["pack"].game if entry.get("pack") else ""
        return selected

    def _check_java(self, path: str) -> None:
        self._java_request += 1
        request = self._java_request
        version = self._game_version()
        manager = self.app.java_manager
        is_pack = self.app.selected_version.startswith("pack:")
        if is_pack:
            manager = JavaManager(self.app.pack_store.runtime)
        self.java_path = path
        self._validated_version = None
        pending_change = path and path != self.original["java_path"]
        self.save_button.configure(state="disabled" if pending_change else "normal")
        self.java_info_label.configure(text=tr("java_search"))

        def worker() -> None:
            error = ""
            try:
                candidate = manager.validate_manual(path, version) if path else manager.best_for_version(version)
            except (OSError, ValueError, RuntimeError) as exc:
                candidate = None
                error = str(exc) or tr("java_failed")
            self.app.post(self._java_checked, request, version, candidate, error)

        threading.Thread(target=worker, daemon=True, name="ftx-java-check").start()

    def _java_checked(self, request: int, version: str, candidate: JavaCandidate | None, error: str) -> None:
        if request != self._java_request or not self.winfo_exists():
            return
        if version != self._game_version():
            self._check_java(self.java_path)
            return
        self._validated_version = version
        self._java_error = error
        label = tr("java_failed") if error else tr("java_not_found")
        if candidate:
            # Keep the Save row visible even for long manual installation paths.
            path = candidate["path"]
            width = self.java_info_label.cget("wraplength")
            if self.java_info_label.cget("font").measure(path) > 2.5 * width:
                path = f"{path[:12]}…{path[-30:]}"
            label = f"{candidate['version']}\n{path}"
        self.java_info_label.configure(text=label)
        self.save_button.configure(state="normal")

    def _save(self) -> None:
        online = self.account_mode.get() == "Ely.by"
        if online and self.app.ely_session is None and not self.app.ely_active:
            self.open_login()
            return
        nickname = self.nickname_entry.get()
        if online:
            nickname = self.original["nickname"]
        else:
            try:
                ConfigManager.validate_nickname(nickname)
            except ValueError as error:
                self._show_tab(tr("launcher_tab"))
                messagebox.showerror("FTX", str(error), parent=self)
                self.nickname_entry.focus_set()
                return
        if self.java_path and self.java_path != self.original["java_path"]:
            if self._validated_version != self._game_version():
                self._check_java(self.java_path)
                return
            if self._java_error:
                self._show_tab(tr("game_tab"))
                messagebox.showerror("FTX", self._java_error, parent=self)
                return
        values = {
            "language": next(code for code, label in LANGUAGES.items() if label == self.language.get()),
            "account_mode": "ely" if online else "offline",
            "nickname": nickname,
            "ram_mb": round(self.ram_slider.get()),
            "ram_auto": self.ram_auto,
            "show_snapshots": bool(self.snapshots_switch.get()),
            "show_installed_only": bool(self.installed_only_switch.get()),
            "java_mode": "manual" if self.java_path else "auto",
            "java_path": self.java_path,
        }
        edits = {key: value for key, value in values.items() if value != self.original[key]}
        # Keep coupled choices together when another launcher edited the file.
        for first, second in (("java_mode", "java_path"), ("ram_auto", "ram_mb")):
            if first in edits or second in edits:
                edits.update({first: values[first], second: values[second]})
        if self.profile_changes:
            edits["profiles"] = self.profile_changes.copy()
        if self.app.save_settings(edits):
            self.destroy()
