from __future__ import annotations

import ctypes
import os
from time import perf_counter
from tkinter import Canvas, Frame, Misc, TclError

import customtkinter as ctk
from PIL import Image, ImageTk

from launcher.paths import ASSETS_DIR

LOGO_PATH = ASSETS_DIR / "logo.jpg"
LOGO_ICON_PATH = ASSETS_DIR / "logo.ico"

COLORS = {
    "background": "#0E0E11",
    "surface": "#18181D",
    "surface_hover": "#25252D",
    "focus": "#C4B5FD",
    "border": "#27272F",
    "text": "#F4F4F6",
    "muted": "#8E8E98",
    "accent": "#7C3AED",
    "accent_hover": "#6D28D9",
}


def _reveal_control(event) -> None:
    """Keep tab focus inside the visible part of a scrollable form."""
    widget = event.widget
    parent = widget.master
    while parent and not isinstance(parent, ctk.CTkScrollableFrame):
        parent = parent.master
    if parent is None:
        return
    canvas: Canvas = parent.master
    y = widget.winfo_rooty() - canvas.winfo_rooty()
    below = y + widget.winfo_height() - canvas.winfo_height()
    if y < 0 or below > 0:
        offset = canvas.canvasy(0) + (y - 5 if y < 0 else below + 5)
        canvas.yview_moveto(offset / max(1, parent.winfo_height()))


def _keyboard_control(widget) -> None:
    # CTk forwards .bind() to its canvas. Tab visits the actual Tk frame.
    Frame.configure(widget, takefocus=lambda _: int(widget.winfo_viewable() and widget.cget("state") != "disabled"))
    border = isinstance(widget, ctk.CTkButton)
    color = "border_color" if border else "text_color"
    previous = {}

    def focus(_event):
        previous[color] = widget.cget(color)
        if border:
            previous["border_width"] = widget.cget("border_width")
            widget.configure(border_width=2, border_color=COLORS["focus"])
        else:
            widget.configure(text_color=COLORS["focus"])

    def blur(_event):
        if previous and widget.cget(color) == COLORS["focus"]:
            widget.configure(**previous)

    def activate(_event):
        if border:
            widget.invoke()
        else:
            widget.toggle()
        return "break"

    Frame.bind(widget, "<FocusIn>", focus)
    Frame.bind(widget, "<FocusOut>", blur)
    Frame.bind(widget, "<Return>", activate)
    Frame.bind(widget, "<space>", activate)


def enable_keyboard(root: Misc) -> None:
    """Make CTk controls, including individual segments, operable from Tab."""
    for widget in root.winfo_children():
        if isinstance(widget, (ctk.CTkButton, ctk.CTkCheckBox, ctk.CTkSwitch)):
            # Tcl may cache the numeric zero as an int or return its text form.
            if str(Frame.cget(widget, "takefocus")) in ("", "0"):
                _keyboard_control(widget)
        else:
            enable_keyboard(widget)


class DialogScrollFrame(ctk.CTkScrollableFrame):
    """Keep CTk's wheel bindings local to the dialog and its lifetime."""

    def __init__(self, *args, **kwargs):
        self._dialog_bindings = []
        super().__init__(*args, **kwargs)

    def bind_all(self, sequence, func, add=None):
        binding = self.winfo_toplevel().bind(sequence, func, add=add)
        self._dialog_bindings.append((sequence, binding))
        return binding

    def destroy(self):
        dialog = self.winfo_toplevel()
        for sequence, binding in self._dialog_bindings:
            dialog.unbind(sequence, binding)
        self._dialog_bindings.clear()
        super().destroy()


def _set_windows_app_id() -> None:
    if os.name != "nt":
        return
    try:
        set_app_id = ctypes.WinDLL("shell32").SetCurrentProcessExplicitAppUserModelID
        set_app_id.argtypes = [ctypes.c_wchar_p]
        set_app_id.restype = ctypes.c_long
        set_app_id("FTX.Launcher")
    except (AttributeError, OSError):
        pass


def _set_window_icon(window: ctk.CTk | ctk.CTkToplevel) -> None:
    try:
        if os.name == "nt" and LOGO_ICON_PATH.is_file():
            window.iconbitmap(str(LOGO_ICON_PATH))
            return
        icon = ImageTk.PhotoImage(Image.open(LOGO_PATH).convert("RGBA").resize((32, 32), Image.Resampling.LANCZOS))
        window.iconphoto(True, icon)
        window._ftx_icon_photo = icon
    except (OSError, TclError, AttributeError):
        pass


def _colorref(hex_color: str) -> int:
    red = int(hex_color[1:3], 16)
    green = int(hex_color[3:5], 16)
    blue = int(hex_color[5:7], 16)
    return red | (green << 8) | (blue << 16)


def _apply_windows_titlebar(window: ctk.CTk | ctk.CTkToplevel) -> None:
    if os.name != "nt":
        return
    try:
        user32 = ctypes.WinDLL("user32")
        get_ancestor = user32.GetAncestor
        get_ancestor.argtypes = [ctypes.c_void_p, ctypes.c_uint]
        get_ancestor.restype = ctypes.c_void_p
        widget_hwnd = ctypes.c_void_p(window.winfo_id())
        hwnd = get_ancestor(widget_hwnd, 2) or widget_hwnd  # GA_ROOT
        dwm = ctypes.WinDLL("dwmapi")
        set_attribute = dwm.DwmSetWindowAttribute
        set_attribute.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_void_p, ctypes.c_uint]
        set_attribute.restype = ctypes.c_long

        dark_mode = ctypes.c_int(1)
        for attribute in (20, 19):  # DWMWA_USE_IMMERSIVE_DARK_MODE
            result = set_attribute(hwnd, attribute, ctypes.byref(dark_mode), ctypes.sizeof(dark_mode))
            if result == 0:
                break

        for attribute, color in (
            (34, COLORS["border"]),
            (35, COLORS["surface"]),
            (36, COLORS["text"]),
        ):
            value = ctypes.c_int(_colorref(color))
            set_attribute(hwnd, attribute, ctypes.byref(value), ctypes.sizeof(value))
    except (AttributeError, OSError, TclError, TypeError, ValueError):
        pass


def cancel_widget_timers(parent: Misc) -> None:
    """Cancel only this subtree's callbacks before Tk deletes their Tcl commands."""
    if parent._tclCommands is None:
        return
    commands = set()
    widgets = [parent]
    while widgets:
        widget = widgets.pop()
        commands.update(widget._tclCommands or ())
        widgets.extend(widget.children.values())
    tk = parent.tk
    for timer in tk.splitlist(tk.call("after", "info")):
        command, _ = tk.splitlist(tk.call("after", "info", timer))
        if command in commands:
            tk.call("after", "cancel", timer)


class LauncherDialog(ctk.CTkToplevel):
    """Build offscreen, then show the finished dialog in one place."""

    # CTk's Windows title bar update hides and remaps the window after resizable().
    # FTX already sets the native title bar colors, so skip that extra cycle.
    _deactivate_windows_window_header_manipulation = True
    _FADE_SECONDS = 0.18

    def __init__(self, app: ctk.CTk | ctk.CTkToplevel, title: str):
        super().__init__(app, fg_color=COLORS["background"])
        self.withdraw()
        self.title(title)
        self.transient(app)
        self.resizable(False, False)
        _set_window_icon(self)

    def _show_centered(self, width: int, height: int) -> None:
        enable_keyboard(self)
        self.bind("<FocusIn>", _reveal_control, add="+")
        # Tk uses physical screen coordinates, while CTk scales only the size.
        scale = self._get_window_scaling()
        w, h = round(width * scale), round(height * scale)
        x = self.master.winfo_rootx() + (self.master.winfo_width() - w) // 2
        y = self.master.winfo_rooty() + (self.master.winfo_height() - h) // 2
        x = max(0, min(x, self.winfo_screenwidth() - w))
        y = max(36, min(y, self.winfo_screenheight() - h - 55))
        self.geometry(f"{width}x{height}+{x}+{y}")
        try:
            self.attributes("-alpha", 0.0)
        except TclError:
            animate = False
        else:
            animate = True
        self.deiconify()
        _apply_windows_titlebar(self)
        self.grab_set()
        if animate:
            self.after_idle(self._start_fade)

    def _start_fade(self) -> None:
        # Finish laying out child controls while invisible, before starting the clock.
        self.update_idletasks()
        if self.winfo_exists():
            self.after(12, self._fade_in, perf_counter(), 0.0)

    def _fade_in(self, previous: float, elapsed: float) -> None:
        now = perf_counter()
        # A slow frame (e.g. when the version catalog arrives) must not skip the fade.
        elapsed += min(now - previous, 0.025)
        t = min(1.0, elapsed / self._FADE_SECONDS)
        self.attributes("-alpha", t * t * (3 - 2 * t))
        if t < 1.0:
            self.after(12, self._fade_in, now, elapsed)

    def destroy(self) -> None:
        cancel_widget_timers(self)
        super().destroy()
