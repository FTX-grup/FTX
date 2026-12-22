"""Main window layout. All actions are supplied by the launcher controller."""
from __future__ import annotations

from collections.abc import Callable

import customtkinter as ctk

from launcher.core.version_catalog import CatalogChoice, Entry, LaunchAction
from launcher.i18n import tr
from launcher.ui.launcher_theme import COLORS, _apply_windows_titlebar, _set_window_icon, enable_keyboard
from launcher.ui.version_dropdown import VersionDropdown, version_content

_VERSION_WIDTH = 220
_PACK_WIDTH = 46
_ROW_GAP = 14
_ROW_WIDTH = _VERSION_WIDTH + _ROW_GAP + _PACK_WIDTH


class MainWindow(ctk.CTk):
    def __init__(self) -> None:
        super().__init__()
        ctk.set_appearance_mode("dark")
        ctk.set_default_color_theme("dark-blue")
        self.title("FTX")
        _set_window_icon(self)
        self.after(150, _apply_windows_titlebar, self)
        scale = self._get_window_scaling()
        width = min(900, int((self.winfo_screenwidth() - 36) / scale))
        height = min(560, int((self.winfo_screenheight() - 100) / scale))
        self.geometry(f"{width}x{height}")
        self.resizable(False, False)
        self.configure(fg_color=COLORS["background"])
        self._center_window()

    def _center_window(self) -> None:
        self.update_idletasks()
        x = max(0, (self.winfo_screenwidth() - self.winfo_width()) // 2)
        y = max(0, (self.winfo_screenheight() - self.winfo_height()) // 2)
        self.geometry(f"+{x}+{max(36, y)}")

    def _build_ui(self, select: Callable[[str], None], add_pack: Callable[[], None],
                  primary: Callable[[], None], settings: Callable[[], None]) -> None:
        center = ctk.CTkFrame(self, fg_color="transparent", width=320, height=200)
        center.place(relx=0.5, rely=0.5, anchor="center")
        center.grid_columnconfigure(0, weight=1)
        ctk.CTkLabel(
            center,
            text="FTX",
            text_color=COLORS["text"],
            font=ctk.CTkFont(size=36, weight="bold"),
        ).grid(row=0, column=0, pady=(0, 19))

        version_row = ctk.CTkFrame(center, fg_color="transparent", width=_ROW_WIDTH, height=42)
        version_row.grid(row=1, column=0, pady=(0, 14))
        version_row.pack_propagate(False)
        self.version_button = ctk.CTkButton(
            version_row,
            text=tr("versions_loading"),
            width=_VERSION_WIDTH,
            height=42,
            fg_color=COLORS["surface"],
            hover_color="#202027",
            border_width=1,
            border_color=COLORS["border"],
            text_color=COLORS["text"],
            font=ctk.CTkFont(size=14),
            state="disabled", command=lambda: self.dropdown.toggle(),
        )
        self.pack_button = ctk.CTkButton(
            version_row, text="+", width=_PACK_WIDTH, height=42, corner_radius=9,
            fg_color=COLORS["surface"], hover_color=COLORS["surface_hover"],
            border_width=1, border_color=COLORS["border"], text_color=COLORS["text"],
            font=ctk.CTkFont(size=24), command=add_pack,
        )
        self.pack_button.pack(side="right", fill="y")
        self.version_button.pack(side="left", fill="both", expand=True, padx=(0, _ROW_GAP))

        self.play_button = ctk.CTkButton(
            center,
            text=tr("download"), state="disabled",
            width=_ROW_WIDTH,
            height=52,
            fg_color=COLORS["accent"],
            hover_color=COLORS["accent_hover"],
            text_color=COLORS["text"],
            font=ctk.CTkFont(size=17, weight="bold"),
            command=primary,
        )
        self.play_button.grid(row=2, column=0)

        self.progress = ctk.CTkProgressBar(
            center,
            width=_ROW_WIDTH,
            height=6,
            progress_color=COLORS["accent"],
            fg_color=COLORS["border"],
        )
        self.progress.set(0)
        self.progress.grid(row=3, column=0, pady=(16, 6))
        self.progress.grid_remove()
        self.status_label = ctk.CTkLabel(
            center,
            text="",
            text_color=COLORS["muted"],
            font=ctk.CTkFont(size=12), wraplength=_ROW_WIDTH,
            height=18,
        )
        self.status_label.grid(row=4, column=0)
        self.status_label.grid_remove()

        self.settings_button = ctk.CTkButton(
            self,
            text="⚙",
            width=40,
            height=40,
            corner_radius=9,
            fg_color=COLORS["surface"],
            hover_color=COLORS["surface_hover"],
            border_width=1,
            border_color=COLORS["border"],
            text_color=COLORS["muted"],
            font=ctk.CTkFont(size=19),
            command=settings,
        )
        self.settings_button.place(relx=1.0, rely=1.0, x=-20, y=-20, anchor="se")
        self.account_label = ctk.CTkLabel(
            self, text="", text_color=COLORS["muted"], font=ctk.CTkFont(size=12), anchor="w",
        )
        self.account_label.place(x=24, rely=1.0, y=-40, anchor="w")
        self.pack_hint = ctk.CTkLabel(self, text=tr("pack_add_hint"), text_color=COLORS["text"],
                                      fg_color=COLORS["surface"], corner_radius=6, padx=10)
        self.pack_button.bind("<Enter>", lambda _: self._pack_hint(True), add="+")
        self.pack_button.bind("<Leave>", lambda _: self._pack_hint(False), add="+")
        enable_keyboard(self)
        self.dropdown = VersionDropdown(self, self.version_button, select, width=_VERSION_WIDTH)
        self.bind("<Escape>", lambda _: self.dropdown.close())

    def _pack_hint(self, show: bool) -> None:
        if show and self.pack_button.cget("state") == "normal":
            self.pack_hint.place(in_=self.pack_button, relx=1, rely=0, y=-5, anchor="se")
            self.pack_hint.lift()
        else:
            self.pack_hint.place_forget()

    def _display_choice(self, choice: CatalogChoice, entry: Entry,
                        has_items: bool, empty: str, session_only: bool) -> None:
        version = choice.version
        fallback = tr("choose_version") if has_items else empty
        title, icon = version_content(entry or {"id": version or fallback}, self.version_button, _VERSION_WIDTH - 64)
        self.version_button.configure(text=title, image=icon, state="normal", require_redraw=True)
        notice = choice.notice
        caption = choice.action.label if version or choice.action != LaunchAction.CHECK else empty
        state = "disabled" if choice.action == LaunchAction.CHECK else "normal"
        self.play_button.configure(text=caption, state=state)

        if session_only:
            notice = tr("session_only")
        if notice:
            self.status_label.configure(text=notice)
            self.status_label.grid()
        else:
            self.status_label.grid_remove()
