"""Version list with a fixed number of reusable rows."""
from __future__ import annotations

from collections.abc import Callable
from tkinter import Misc, StringVar
from typing import Any

import customtkinter as ctk
from PIL import Image

from launcher.i18n import tr
from launcher.ui.launcher_theme import COLORS


def version_content(item: dict, button: ctk.CTkButton, width: int) -> tuple[str, ctk.CTkImage | None]:
    if item.get("type") != "pack" and not item.get("pack"):
        return item["id"], None
    if "thumbnail" not in item and item.get("icon"):
        try:
            with Image.open(item["icon"]) as icon:
                item["thumbnail"] = ctk.CTkImage(icon.convert("RGBA"), size=(23, 23))
        except (OSError, ValueError, Image.DecompressionBombError):
            item["thumbnail"] = None
    text = item.get("label", item["id"])
    font = button.cget("font")
    if font.measure(text) > width:
        while text and font.measure(text + "…") > width:
            text = text[:-1]
        text += "…"
    return text, item.get("thumbnail")


def _matches(items: list[dict[str, Any]], query: str) -> list[dict[str, Any]]:
    """Prefer exact version IDs and preserve catalog order within each group."""
    query = query.strip().casefold()
    if not query:
        return items
    exact, prefixes, partial, compact = [], [], [], []
    for item in items:
        version = item.get("label", item["id"]).casefold()
        if version == query:
            exact.append(item)
        elif version.startswith(query):
            prefixes.append(item)
        elif query in version:
            partial.append(item)
        elif query.isalnum() and query in "".join(c for c in version if c.isalnum()):
            # Keep the shortcut "121" without confusing "1.21" with "1.2.1".
            compact.append(item)
    return exact + prefixes + partial + compact


class VersionDropdown:
    ROW_HEIGHT = 38
    ROW_COUNT = 5

    def __init__(self, app: ctk.CTk | ctk.CTkToplevel, anchor: ctk.CTkButton,
                 on_select: Callable[[str], None], width: int = 280) -> None:
        self.app = app
        self.anchor = anchor
        self.on_select = on_select
        self.pack_title_width = width - 82
        self.items: list[dict[str, Any]] = []
        self.installed_ids: set[str] = set()
        self.visible_items: list[dict[str, Any]] = []
        self.selected_id = ""
        self.empty_text = tr("versions_loading")
        self.start_index = 0
        self.cursor = 0
        self.row_limit = self.ROW_COUNT
        self.is_open = False

        self.overlay = ctk.CTkFrame(
            app, width=width, height=54 + self.ROW_COUNT * self.ROW_HEIGHT,
            fg_color=COLORS["surface"], border_width=1, border_color=COLORS["border"], corner_radius=10,
        )
        self.search_variable = StringVar(master=self.overlay)
        self.search = ctk.CTkEntry(
            self.overlay, width=width - 20, height=34, textvariable=self.search_variable,
            border_color=COLORS["border"], fg_color=COLORS["background"], text_color=COLORS["text"],
        )
        self.search.place(x=9, y=8)
        self.search.bind("<Return>", self._select_first_match)
        self.search.bind("<Up>", lambda _: self._move(-1))
        self.search.bind("<Down>", lambda _: self._move(1))
        self.search.bind("<Prior>", lambda _: self._move(-self.row_limit))
        self.search.bind("<Next>", lambda _: self._move(self.row_limit))
        self.search.bind("<Tab>", self._leave)
        self.search.bind("<Shift-Tab>", self._leave)
        self.search.bind("<Escape>", self._leave)
        # CTkEntry disables its built-in placeholder when a StringVar is bound.
        self.hint = ctk.CTkLabel(
            self.overlay, text=tr("search_version"), height=22,
            fg_color=COLORS["background"], text_color=COLORS["muted"],
        )
        self.hint.bind("<Button-1>", lambda _: self.search.focus_set())
        self.empty_label = ctk.CTkLabel(
            self.overlay, text="", width=width - 32, height=self.ROW_HEIGHT - 2,
            text_color=COLORS["muted"], font=ctk.CTkFont(size=12), anchor="w",
        )
        self.row_buttons = [
            ctk.CTkButton(
                self.overlay, text="", width=width - 24, height=self.ROW_HEIGHT - 2, anchor="w",
                corner_radius=6, fg_color="transparent", hover_color=COLORS["surface_hover"],
                text_color=COLORS["text"], font=ctk.CTkFont(size=13),
            )
            for _ in range(self.ROW_COUNT)
        ]
        self.search_variable.trace_add("write", self._filter)
        app.bind("<Button-1>", self._close_on_outside_click, add="+")
        app.bind("<MouseWheel>", self._on_mousewheel, add="+")
        if app.tk.call("tk", "windowingsystem") == "x11":
            app.bind("<Button-4>", self._on_mousewheel, add="+")
            app.bind("<Button-5>", self._on_mousewheel, add="+")

    def refresh_language(self) -> None:
        self.hint.configure(text=tr("search_version"))

    def set_items(
        self, items: list[dict[str, Any]], installed_ids: set[str], empty_text: str | None = None,
        *, selected_id: str = "",
    ) -> None:
        selection_changed = self.selected_id != selected_id
        self.selected_id = selected_id
        self.items = items
        self.installed_ids = installed_ids
        self.empty_text = empty_text if empty_text is not None else tr("versions_not_installed")
        if self.is_open:
            if self.search_variable.get().strip():
                # An exact match arriving from the remote catalog wins over a prefix.
                self._filter()
                return
            # Refresh status and new results without reordering existing rows under the pointer.
            by_id = {item["id"]: item for item in self.items}
            previous = [by_id.pop(item["id"]) for item in self.visible_items if item["id"] in by_id]
            self.visible_items = previous + list(by_id.values())
            if selection_changed:
                self._focus_selection()
            self._layout_rows()

    def toggle(self) -> None:
        if self.is_open:
            self.close()
        else:
            self.open()

    def open(self) -> None:
        if self.is_open:
            return
        self.is_open = True
        # Compare physical pixels, then let Tk follow the anchor as its DPI changes.
        above = self.anchor.winfo_rooty() - self.app.winfo_rooty()
        below = self.app.winfo_height() - above - self.anchor.winfo_height()
        scale = self.overlay._get_widget_scaling() if isinstance(self.overlay, Misc) else 1
        space = int(max(above, below) / scale) - 60
        self.row_limit = max(1, min(self.ROW_COUNT, space // self.ROW_HEIGHT))
        self.search_variable.set("")  # Fires the trace even for an empty string.
        if below < above:
            self.overlay.place(in_=self.anchor, rely=0, y=-6, anchor="sw")
        else:
            self.overlay.place(in_=self.anchor, rely=1, y=6, anchor="nw")
        self.overlay.lift()
        self.search.focus_set()

    def close(self) -> None:
        if self.is_open:
            self.is_open = False
            self.overlay.place_forget()
            if isinstance(self.anchor, Misc):
                Misc.focus_set(self.anchor)

    def _leave(self, _event: Any) -> str:
        self.close()
        return "break"

    def _filter(self, *_args: str) -> None:
        query = self.search_variable.get()
        if query:
            self.hint.place_forget()
        else:
            self.hint.place(x=20, y=14)
        self.visible_items = _matches(self.items, query)
        if query.strip():
            self.start_index = self.cursor = 0
        else:
            self._focus_selection()
        self._layout_rows()

    def _focus_selection(self) -> None:
        self.cursor = next((i for i, item in enumerate(self.visible_items)
                            if item["id"] == self.selected_id), 0)
        # Leave two versions above the selection, even on a short last page.
        self.start_index = max(0, self.cursor - min(2, self.row_limit - 1))

    def _layout_rows(self) -> None:
        self.cursor = min(self.cursor, max(0, len(self.visible_items) - 1))
        self.start_index = min(self.start_index, self.cursor)
        count = max(1, min(self.row_limit, len(self.visible_items) - self.start_index))
        self.overlay.configure(height=54 + count * self.ROW_HEIGHT)
        self._render_rows()

    def _move(self, delta: int) -> str:
        if self.visible_items:
            self.cursor = max(0, min(self.cursor + delta, len(self.visible_items) - 1))
            self.start_index = min(self.cursor, max(self.start_index, self.cursor - self.row_limit + 1))
            self._layout_rows()
        return "break"

    def _render_rows(self) -> None:
        if self.visible_items:
            self.empty_label.place_forget()
        else:
            self.empty_label.configure(text=tr("no_results") if self.items else self.empty_text)
            self.empty_label.place(x=15, y=49)
        for slot, button in enumerate(self.row_buttons):
            index = self.start_index + slot
            if slot >= self.row_limit or index >= len(self.visible_items):
                button.place_forget()
                continue
            item = self.visible_items[index]
            version = item["id"]
            selected = version == self.selected_id
            background = COLORS["surface_hover"] if index == self.cursor else "transparent"
            installed = version in self.installed_ids
            prefix = "↻  " if item.get("broken") else "✓  " if installed else ""
            title, icon = version_content(item, button, self.pack_title_width)
            button.configure(
                text=title if icon else prefix + title, image=icon, require_redraw=True,
                fg_color="#291B45" if selected else background,
                hover_color="#392659" if selected else COLORS["surface_hover"],
                text_color="#A78BFA" if installed else COLORS["text"],
                command=lambda selected=version: self._select(selected),
            )
            button.place(x=11, y=49 + slot * self.ROW_HEIGHT)

    def _select_first_match(self, _event: Any) -> str:
        if self.is_open and self.visible_items:
            self._select(self.visible_items[self.cursor]["id"])
        return "break"

    def _select(self, version: str) -> None:
        self.close()
        self.on_select(version)

    @staticmethod
    def _inside(widget: Any, parent: Any) -> bool:
        return widget is parent or str(widget).startswith(f"{parent}.")

    def _close_on_outside_click(self, event: Any) -> None:
        # CTkButton toggles on release, so a press on the anchor must not close it.
        if self.is_open and not any(self._inside(event.widget, parent) for parent in (self.overlay, self.anchor)):
            self.close()

    def _on_mousewheel(self, event: Any) -> None:
        if not self.is_open:
            return
        target = self.app.winfo_containing(event.x_root, event.y_root)
        if not self._inside(target, self.overlay):
            return
        direction = -1 if event.num == 4 or event.delta > 0 else 1
        if direction > 0 and self.start_index + self.row_limit >= len(self.visible_items):
            return
        self.start_index = max(0, self.start_index + direction)
        self.cursor = max(self.start_index, min(self.cursor, self.start_index + self.row_limit - 1))
        self._layout_rows()
