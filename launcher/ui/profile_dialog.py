"""FTX folder choice for a game version, or a short notice for a modpack."""
from __future__ import annotations

from contextlib import suppress
from math import ceil
from tkinter import TclError

import customtkinter as ctk

from launcher.i18n import tr
from launcher.ui.launcher_theme import COLORS, LauncherDialog
from launcher.ui.pack_icon import glyph


class ProfileDialog(LauncherDialog):
    def __init__(self, parent: ctk.CTk | ctk.CTkToplevel, version: str | None):
        super().__init__(parent, f"{tr('game_folder')} — FTX")
        self.result: bool | None = None
        self.bind("<Escape>", lambda _: self.destroy())

        header = ctk.CTkFrame(self, fg_color="transparent")
        header.pack(fill="x", padx=24, pady=(22, 0))
        ctk.CTkLabel(
            header, text="", image=ctk.CTkImage(glyph("folder"), size=(26, 26)),
            width=48, height=48, fg_color="#291B45", corner_radius=12,
        ).pack(side="left", padx=(0, 14))
        ctk.CTkLabel(
            header, text=tr("profile_title"), font=ctk.CTkFont(size=21, weight="bold"),
            text_color=COLORS["text"], anchor="w",
        ).pack(fill="x")
        subtitle = tr("choose_profile", version=version) if version else tr("pack_separate")
        ctk.CTkLabel(
            header, text=subtitle, height=20, text_color="#BCB9CC", wraplength=378,
            justify="left", anchor="w",
        ).pack(fill="x")

        if version:
            ctk.CTkLabel(
                self, text=tr("profile_details"), text_color=COLORS["text"], font=ctk.CTkFont(size=14),
                wraplength=440, justify="left", anchor="w",
            ).pack(fill="x", padx=24, pady=(18, 10))
            ctk.CTkLabel(
                self, text=tr("profile_change"), text_color=COLORS["muted"],
                wraplength=440, justify="left", anchor="w",
            ).pack(fill="x", padx=24)

        footer = ctk.CTkFrame(self, fg_color="transparent")
        footer.pack(fill="x", padx=24, pady=22)
        font = ctk.CTkFont(size=13, weight="bold")
        self.primary = ctk.CTkButton(
            footer, text=tr("profile_separate") if version else tr("profile_ok"),
            command=(lambda: self._choose(True)) if version else self.destroy,
            fg_color=COLORS["accent"], hover_color=COLORS["accent_hover"], text_color=COLORS["text"],
            width=156 if version else 108, height=38, corner_radius=9, font=font,
        )
        self.primary.pack(side="right")
        if version:
            self.shared = ctk.CTkButton(
                footer, text=tr("profile_shared"), command=lambda: self._choose(False),
                fg_color=COLORS["surface"], border_width=1, border_color=COLORS["border"],
                hover_color=COLORS["surface_hover"], text_color=COLORS["text"], width=132, height=38, corner_radius=9, font=font,
            )
            self.shared.pack(side="right", padx=(0, 10))
            self.cancel = ctk.CTkButton(
                footer, text=tr("cancel"), command=self.destroy, width=96, height=38, corner_radius=9,
                fg_color="transparent", hover_color=COLORS["surface"], text_color="#BCB9CC", font=font,
            )
            self.cancel.pack(side="left")

        self.bind("<Return>", self._activate)
        self.bind("<space>", self._activate)
        # Measure wrapped text before the fade, including long loader version IDs.
        self.update_idletasks()
        self._show_centered(488, ceil(self.winfo_reqheight() / self._get_window_scaling()))
        self.focus_set()

    def _activate(self, event) -> None:
        button = event.widget if isinstance(event.widget, ctk.CTkButton) else self.primary
        button.invoke()

    def _choose(self, separate: bool) -> None:
        self.result = separate
        self.destroy()


def ask_profile(parent: ctk.CTk | ctk.CTkToplevel, version: str | None) -> bool | None:
    """Return True for separate, False for shared and None if no choice was made."""
    previous_grab = parent.grab_current()
    previous_focus = parent.focus_get()
    dialog = ProfileDialog(parent, version)
    try:
        parent.wait_window(dialog)
    finally:
        # Settings is itself modal when the user changes a previous choice.
        with suppress(TclError):
            if previous_grab is not None and previous_grab.winfo_exists():
                previous_grab.grab_set()
            if previous_focus is not None and previous_focus.winfo_exists():
                previous_focus.focus_set()
    return dialog.result
