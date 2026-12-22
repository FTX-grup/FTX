"""Create a private FTX game directory or import a Modrinth client pack."""
from __future__ import annotations

import random
import threading
from collections.abc import Callable
from dataclasses import replace
from pathlib import Path
from tkinter import Frame, filedialog, messagebox
from typing import TYPE_CHECKING
from xml.etree.ElementTree import ParseError
from zipfile import BadZipFile

import customtkinter as ctk
import requests
from PIL import Image

from launcher.core.launch_tasks import Cancelled, Progress
from launcher.core.modpacks import LOADERS, Archive, Pack, read_mrpack
from launcher.downloads.loaders import loader_versions
from launcher.i18n import tr
from launcher.ui import pack_icon
from launcher.ui.launcher_theme import COLORS, DialogScrollFrame, LauncherDialog
from launcher.ui.version_dropdown import VersionDropdown

if TYPE_CHECKING:
    from launcher.ui.app import LauncherApp


def _button(parent, text: str, command: Callable, width: int, height: int = 34, glyph: str = "") -> ctk.CTkButton:
    return ctk.CTkButton(
        parent, text=text, command=command, width=width, height=height, corner_radius=9,
        image=ctk.CTkImage(pack_icon.glyph(glyph), size=(16, 16)) if glyph else None,
        border_width=1, border_color=COLORS["border"], fg_color=COLORS["surface"],
        text_color=COLORS["text"], text_color_disabled=COLORS["muted"],
        hover_color=COLORS["surface_hover"], font=ctk.CTkFont(size=13, weight="bold"),
    )


def _row(parent, **kwargs) -> ctk.CTkFrame:
    row = ctk.CTkFrame(parent, fg_color="transparent", corner_radius=0)
    row.pack(fill="x", **kwargs)
    return row


class _Choice(ctk.CTkButton):
    """The mark is an overlay so selection never moves the caption or adjacent buttons."""

    def __init__(self, parent, text: str, command: Callable):
        super().__init__(parent, text=text, command=command, width=30, height=34, corner_radius=9,
                         border_width=1, font=ctk.CTkFont(size=13, weight="bold"))
        self.mark_offset = -(self.cget("font").measure(text) // 2 + 4)
        self.mark = ctk.CTkLabel(self, text="✓", width=14, height=16, text_color="#C4B5FD",
                                 fg_color="#291B45", bg_color="#291B45", font=ctk.CTkFont(size=13, weight="bold"))
        self.mark.bind("<ButtonRelease-1>", lambda _: self.invoke())

    def highlight(self, active: bool, enabled: bool) -> None:
        self.configure(
            state="normal" if enabled else "disabled",
            fg_color="#291B45" if active else COLORS["surface"],
            border_color="#8B5CF6" if active else COLORS["border"],
            text_color="#C4B5FD" if active else COLORS["text"],
            text_color_disabled="#C4B5FD" if active else COLORS["muted"],
            hover_color="#291B45" if active else COLORS["surface_hover"],
        )
        if active:
            self.mark.place(relx=0.5, x=self.mark_offset, rely=0.5, anchor="e")
        else:
            self.mark.place_forget()


def _choices(parent, labels: dict[str, str], command: Callable) -> dict[str, _Choice]:
    row = ctk.CTkFrame(parent, height=34, fg_color="transparent", corner_radius=0)
    row.pack(fill="x")
    row.grid_propagate(False)
    row.grid_rowconfigure(0, weight=1)
    buttons = {}
    for i, (key, text) in enumerate(labels.items()):
        row.grid_columnconfigure(i, weight=6 if key == "neoforge" else 5, uniform="choices")
        button = _Choice(row, text, lambda value=key: command(value))
        button.grid(row=0, column=i, sticky="nsew", padx=(6 if i else 0, 0))
        buttons[key] = button
    return buttons


def _highlight(buttons, selected, enabled) -> None:
    for key, button in buttons.items():
        button.highlight(key == selected, key in enabled)


class PackDialog(LauncherDialog):
    def __init__(self, app: LauncherApp):
        super().__init__(app, tr("packs_title"))
        self.app = app
        self.protocol("WM_DELETE_WINDOW", self.close)
        self.bind("<Escape>", self._escape)
        self.task: Progress | None = None
        self.archive: Archive | None = None
        self.loader = "fabric"
        self.game = ""
        self.mode = "stable"
        self.version = ""
        self.stable = ""
        self.versions: list[str] = []
        self.request = 0
        self.palette = 0
        self.decorated = False
        self.picture = pack_icon.cube()
        self.draft_name = ""
        self.mods: tuple[Path, ...] = ()

        height = min(628, int((self.winfo_screenheight() - 100) / self._get_window_scaling()))
        self._build(height)
        self._show_icon()
        self.update_games()
        self._show_centered(548, height)

    def _build(self, height: int) -> None:
        header = _row(self, padx=24, pady=16)
        self.heading = ctk.CTkLabel(header, text=tr("pack_create_title"), text_color=COLORS["text"],
                                    font=ctk.CTkFont(size=21, weight="bold"))
        self.heading.pack(side="left")
        self.import_button = _button(header, tr("import_mrpack"), self._browse_archive, 155, glyph="download")
        self.import_button.pack(side="right")
        ctk.CTkFrame(self, height=1, fg_color=COLORS["border"]).pack(fill="x")
        footer = _row(self, side="bottom", padx=24, pady=16)
        self.create_button = _button(footer, tr("pack_create_button"), self._submit, 170, 39)
        self.create_button.configure(fg_color=COLORS["accent"], hover_color=COLORS["accent_hover"],
                                     border_width=0, text_color_disabled="#C4B5FD")
        self.create_button.pack(side="right")
        _button(footer, tr("back_arrow"), self._back, 96, 39).pack(side="right", padx=9)
        ctk.CTkFrame(self, height=1, fg_color=COLORS["border"]).pack(fill="x", side="bottom")

        if height < 620:
            self.form = DialogScrollFrame(self, fg_color="transparent", corner_radius=0,
                                          scrollbar_button_color=COLORS["border"])
            self.form.pack(fill="both", expand=True, padx=(24, 8))
        else:
            self.form = ctk.CTkFrame(self, fg_color="transparent", corner_radius=0)
            self.form.pack(fill="both", expand=True, padx=24)

        art = _row(self.form, pady=(18, 0))
        tile = ctk.CTkFrame(art, fg_color=COLORS["surface"], width=106, height=106, corner_radius=16)
        tile.pack(side="left", padx=(0, 12))
        self.preview = ctk.CTkLabel(tile, text="", width=88, height=88)
        self.preview.place(relx=0.5, rely=0.5, anchor="center")
        tools = ctk.CTkFrame(art, fg_color="transparent")
        tools.pack(side="left")
        _button(tools, tr("file"), self._pick_icon, 130, 32, "upload").pack()
        _button(tools, tr("random"), self._shuffle, 130, 32, "shuffle").pack(pady=5)
        _button(tools, tr("decorate"), self._decorate, 130, 32, "star").pack()
        self.mod_tools = ctk.CTkFrame(art, fg_color="transparent")
        self.mod_tools.pack(side="right")
        self.mod_count = ctk.CTkLabel(self.mod_tools, text="", height=32, text_color=COLORS["muted"])
        self.mod_count.pack()
        self.mod_pick = _button(self.mod_tools, tr("mods_pick"), self._pick_mods, 168, 32)
        self.mod_pick.pack(pady=5)
        self.mod_clear = _button(self.mod_tools, tr("mods_clear"), lambda: self._set_mods(()), 168, 32)
        self.mod_clear.pack()
        self._set_mods(())

        def caption(text: str):
            label = ctk.CTkLabel(self.form, text=text, height=19, anchor="w", text_color=COLORS["text"],
                                 font=ctk.CTkFont(size=14, weight="bold"))
            label.pack(fill="x", pady=(14, 6))
            return label

        caption(tr("name"))
        self.name = ctk.CTkEntry(self.form, height=36, corner_radius=9, border_width=1,
                                 font=ctk.CTkFont(size=14), fg_color=COLORS["surface"],
                                 border_color=COLORS["border"], placeholder_text_color=COLORS["muted"])
        self.name.pack(fill="x")
        caption(tr("loader"))
        self.loaders = _choices(self.form, LOADERS, self._choose_loader)
        caption(tr("game_version"))
        self.game_button = _button(self.form, "", lambda: self.games.toggle(), 100, 36)
        self.game_button.pack(fill="x")
        self.games = VersionDropdown(self, self.game_button, self._choose_game, 500)
        self.version_caption = caption(tr("loader_version"))
        labels = {"stable": tr("stable"), "latest": tr("latest"), "other": tr("other")}
        self.modes = _choices(self.form, labels, self._choose_mode)
        self.mode_row = self.modes["stable"].master
        self.version_button = _button(self.form, "", lambda: self.menu.toggle(), 100, 36)
        self.menu = VersionDropdown(self, self.version_button, self._choose_version, 500)
        self.version_hint = ctk.CTkLabel(self.form, text="", anchor="w", height=28, text_color=COLORS["muted"])
        self.retry_button = _button(self.form, tr("loader_retry"), self._load_versions, 100, 36)
        for button in (self.game_button, self.version_button):
            button.configure(anchor="w", border_spacing=8, font=ctk.CTkFont(size=14))
            arrow = ctk.CTkLabel(button, text="", width=14, height=14,
                                 image=ctk.CTkImage(pack_icon.glyph("chevron"), size=(14, 14)))
            arrow.place(relx=1, x=-14, rely=0.5, anchor="e")
            arrow.bind("<ButtonRelease-1>", lambda _, b=button: b.invoke())

        self.extras = ctk.CTkFrame(self.form, fg_color="transparent", corner_radius=0)
        self.optional = ctk.CTkCheckBox(self.extras, text="", fg_color=COLORS["accent"],
                                        hover_color=COLORS["accent_hover"], checkmark_color=COLORS["text"])
        self.summary = ctk.CTkLabel(self.extras, text="", height=34, text_color=COLORS["muted"])
        self.import_note = ctk.CTkLabel(self.form, text=tr("trusted_packs"),
                                        anchor="w", text_color=COLORS["muted"], height=20)

        self.busy = ctk.CTkFrame(self, fg_color=COLORS["background"], corner_radius=0)
        panel = ctk.CTkFrame(self.busy, fg_color="transparent")
        panel.place(relx=0.5, rely=0.5, anchor="center")
        self.status = ctk.CTkLabel(panel, text="", font=ctk.CTkFont(size=16, weight="bold"))
        self.status.pack()
        self.progress = ctk.CTkProgressBar(panel, width=320, height=6, progress_color=COLORS["accent"],
                                           fg_color=COLORS["border"])
        self.progress.pack(pady=20)
        self.cancel_button = _button(panel, tr("cancel"), self.close, 120)
        self.cancel_button.pack()
        Frame.bind(self.cancel_button, "<Tab>", lambda _: "break")
        Frame.bind(self.cancel_button, "<Shift-Tab>", lambda _: "break")

    def _pick_mods(self) -> None:
        paths = filedialog.askopenfilenames(parent=self, title=tr("mods_pick"), filetypes=[("Java", "*.jar")])
        if paths:
            self._set_mods(tuple(dict.fromkeys((*self.mods, *map(Path, paths)))))

    def _set_mods(self, paths: tuple[Path, ...]) -> None:
        self.mods = paths
        self.mod_count.configure(text=tr("mods_count", count=len(paths)))
        self.mod_clear.configure(state="normal" if paths else "disabled")
        if self.loader == "vanilla" and not paths:
            self._display_version(tr("not_required"))

    def _pick_icon(self) -> None:
        path = filedialog.askopenfilename(parent=self, title=tr("pack_icon"),
                                          filetypes=[(tr("images"), "*.png *.jpg *.jpeg *.webp *.ico")])
        if path:
            try:
                self.picture = pack_icon.read_icon(Path(path))
            except (OSError, ValueError, Image.DecompressionBombError):
                messagebox.showerror("FTX", tr("icon_failed"), parent=self)
                return
            self.decorated = False
            self._show_icon()

    def _shuffle(self) -> None:
        self.palette = (self.palette + random.randrange(1, len(pack_icon.PALETTES))) % len(pack_icon.PALETTES)
        self.picture = pack_icon.cube(self.palette)
        self._show_icon()

    def _decorate(self) -> None:
        self.decorated = not self.decorated
        self._show_icon()

    def _show_icon(self) -> None:
        self.icon = pack_icon.decorate(self.picture, self.palette) if self.decorated else self.picture
        self.preview.configure(image=ctk.CTkImage(self.icon, size=(88, 88)))

    def update_games(self) -> None:
        catalog = self.app.catalog
        items = [v for v in catalog.items(self.app.config_data["show_snapshots"], False)
                 if v.get("type") in ("release", "snapshot")]
        installed = {v["id"] for v in items if v.get("installed")}
        self.games.set_items(items, installed, catalog.empty_text(False), selected_id=self.game)
        if self.archive or self.game:
            return
        selected = self.app.selected_version
        if pack := self.app.catalog.local.get(selected, {}).get("pack"):
            selected = pack.game
        ids = [v["id"] for v in items]
        self._choose_game(selected if selected in ids else next(
            (v["id"] for v in items if v["type"] == "release"), ids[0] if ids else ""
        ))

    def _choose_game(self, game: str) -> None:
        self.game = game
        self.games.selected_id = game
        self._load_versions()

    def _choose_loader(self, loader: str) -> None:
        self.loader = loader
        self._load_versions()

    def _load_versions(self) -> None:
        self.request += 1
        request = self.request
        loader, game = self.loader, self.game
        self.versions, self.version, self.stable = [], "", ""
        _highlight(self.loaders, loader, LOADERS)
        self.mod_pick.configure(state="disabled" if loader == "vanilla" else "normal")
        self.name.configure(placeholder_text=f"{LOADERS[loader]} {game}".strip())
        game_text = game or self.app.catalog.empty_text(False)
        self.game_button.configure(text=game_text, state="normal")
        if loader == "vanilla":
            self._display_version(tr("mods_require_loader") if self.mods else tr("not_required"))
            return
        if not game:
            self._display_version(tr("game_prompt"))
            return
        self._display_version(tr("versions_loading"))

        def worker() -> None:
            try:
                versions, stable = loader_versions(loader, game)
            except Exception as error:
                unavailable = (isinstance(error, requests.HTTPError) and error.response is not None
                               and error.response.status_code == 404)
                invalid = isinstance(error, (ValueError, ParseError))
                self.app.post(self._loaded, request, [], "", not unavailable, invalid)
            else:
                self.app.post(self._loaded, request, versions, stable, False)

        threading.Thread(target=worker, daemon=True, name="ftx-loader-list").start()

    def _loaded(self, request: int, versions: list[str], stable: str, failed: bool,
                invalid: bool = False) -> None:
        if self.app.pack_window is not self or request != self.request:
            return
        self.versions, self.stable = versions, stable
        self.menu.set_items([{"id": v} for v in versions], set())
        if failed:
            self.retry_button.configure(text=tr("loader_invalid_retry") if invalid else tr("loader_retry"))
            self._display_version(retry=True)
        elif not versions:
            self._display_version(tr("no_loader_versions"))
        else:
            self._choose_mode("stable" if stable else "latest")

    def _choose_mode(self, mode: str) -> None:
        self.mode = mode
        if mode == "stable":
            self.version = self.stable
        elif mode == "latest":
            self.version = self.versions[0]
        self._display_version()

    def _choose_version(self, version: str) -> None:
        self.version = version
        self.mode = "other"
        self._display_version()

    def _hide_version_controls(self) -> None:
        self.menu.close()
        self.version_button.pack_forget()
        self.version_hint.pack_forget()
        self.retry_button.pack_forget()

    def _display_version(self, text: str = "", retry: bool = False) -> None:
        self._hide_version_controls()
        self.menu.selected_id = self.version
        vanilla = self.loader == "vanilla"
        enabled = set(self.modes) if self.versions else set()
        if not self.stable:
            enabled.discard("stable")
        _highlight(self.modes, self.mode if enabled else "", enabled)
        if retry:
            self.retry_button.pack(fill="x", pady=(8, 0))
        elif text:
            self.version_hint.configure(text=text)
            self.version_hint.pack(fill="x", pady=(8, 0))
        elif self.mode == "other" and self.versions:
            note = tr("stable_suffix") if self.version == self.stable else ""
            self.version_button.configure(text=self.version + note)
            self.version_button.pack(fill="x", pady=(8, 0))
        ready = bool(self.game) and (not self.mods if vanilla else bool(self.version))
        self.create_button.configure(state="normal" if ready else "disabled")

    def _browse_archive(self) -> None:
        path = filedialog.askopenfilename(parent=self, title=tr("import_pack"), filetypes=[("Modrinth", "*.mrpack")])
        if path:
            self._run(tr("reading_pack"), lambda task: read_mrpack(Path(path), task))

    def _preview_archive(self, archive: Archive) -> None:
        if not self.archive:
            self.draft_name = self.name.get()
            self.draft_icon = self.picture, self.palette, self.decorated
        self.mod_tools.pack_forget()
        self.archive = archive
        self.request += 1
        pack = archive.pack
        self.heading.configure(text=tr("import_pack"))
        self.import_button.configure(text=tr("change_file"))
        self.name.delete(0, "end")
        self.name.insert(0, pack.name)
        self.name.configure(placeholder_text=pack.name)
        _highlight(self.loaders, pack.loader, ())
        self.game_button.configure(text=pack.game, state="disabled", text_color_disabled=COLORS["text"])
        self._hide_version_controls()
        self.mode_row.pack_forget()
        self.version_caption.configure(text=tr("pack_loader_version", version=pack.version or tr("not_required")))
        self.extras.pack(fill="x", pady=(10, 8))
        self.optional.pack_forget()
        self.summary.pack_forget()
        count = len(archive.files) + len(archive.overrides)
        self.summary.configure(text=tr("pack_file_count", count=count))
        self.summary.pack(side="left")
        if archive.optional:
            self.optional.configure(text=tr("include_optional", count=len(archive.optional)))
            self.optional.select()
            self.optional.pack(side="right")
        self.import_note.pack(fill="x", pady=(0, 14))
        self.create_button.configure(text=tr("import_button"), state="normal")

    def _back(self) -> None:
        if not self.archive:
            self.close()
            return
        self.archive = None
        self.heading.configure(text=tr("pack_create_title"))
        self.import_button.configure(text=tr("import_mrpack"))
        self.create_button.configure(text=tr("pack_create_button"))
        self.import_note.pack_forget()
        self.extras.pack_forget()
        self.version_caption.configure(text=tr("loader_version"))
        self.mode_row.pack(fill="x")
        self.name.delete(0, "end")
        self.name.insert(0, self.draft_name)
        self.picture, self.palette, self.decorated = self.draft_icon
        self._show_icon()
        self.mod_tools.pack(side="right")
        if self.version and self.versions:
            # The preview only changed the presentation. The pinned loader,
            # its catalog and mode still belong to the original draft.
            _highlight(self.loaders, self.loader, LOADERS)
            self.game_button.configure(text=self.game, state="normal")
            self.name.configure(placeholder_text=f"{LOADERS[self.loader]} {self.game}")
            self._display_version()
        elif self.game:
            self._load_versions()
        else:
            self.update_games()

    def _submit(self) -> None:
        if self.task:
            return
        archive = self.archive
        name = self.name.get().strip()
        try:
            if archive:
                pack = replace(archive.pack, name=name or archive.pack.name)
            else:
                pack = Pack(name or f"{LOADERS[self.loader]} {self.game}", self.game, self.loader, self.version)
        except ValueError as error:
            messagebox.showerror("FTX", str(error), parent=self)
            return
        optional = bool(self.optional.get())
        icon = pack_icon.png_bytes(self.icon)
        mods = () if archive else self.mods
        self._run(tr("import_pack") if archive else tr("pack_create_title"),
                  lambda task: self.app.pack_store.create(
                      pack, icon, task, archive=archive, optional=optional, mods=mods,
                  ))

    def _run(self, title: str, action: Callable[[Progress], Archive | str]) -> None:
        self.games.close()
        self.menu.close()
        task = self.task = Progress()
        task.status(title)
        self.busy.place(x=0, y=0, relwidth=1, relheight=1)
        self.busy.lift()
        Frame.focus_set(self.cancel_button)
        self._poll(task)

        def worker() -> None:
            try:
                result = action(task)
            except Exception as error:
                self.app.post(self._finished, error)
            else:
                self.app.post(self._finished, result)

        threading.Thread(target=worker, daemon=True, name="ftx-pack").start()

    def _poll(self, task: Progress) -> None:
        if task is self.task:
            status, percent = task.snapshot()
            self.status.configure(text=status)
            self.progress.set(percent / 100)
            self.app.after(100, self._poll, task)

    def _finished(self, result: Archive | str | Exception) -> None:
        task, self.task = self.task, None
        self.busy.place_forget()
        if isinstance(result, str):
            self.close()
            self.app.pack_created(result)
            return
        try:
            task.check()
            if isinstance(result, Exception):
                raise result
        except Cancelled:
            return
        except requests.RequestException:
            error = tr("pack_download_failed")
        except (ValueError, BadZipFile, RuntimeError) as exc:
            error = str(exc)
        except OSError:
            error = tr("pack_io_error")
        except Exception:
            error = tr("pack_create_failed")
        else:
            self._preview_archive(result)
            return
        messagebox.showerror("FTX", error, parent=self)

    def _escape(self, _event) -> None:
        if self.games.is_open or self.menu.is_open:
            self.games.close()
            self.menu.close()
        else:
            self.close()

    def close(self) -> None:
        if self.task:
            self.task.cancel()
            return
        self.app.pack_window = None
        self.destroy()
