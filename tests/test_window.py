"""Real Tk layout and shutdown regression tests, hidden on the Windows desktop."""
import json
import os
import time
import tkinter
import unittest
from itertools import pairwise
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch
from zipfile import ZipFile

import customtkinter as ctk

from launcher.core.config_manager import ConfigManager
from launcher.i18n import set_language
from launcher.ui import app as launcher_app
from launcher.ui import pack_dialog
from launcher.ui.launcher_theme import LauncherDialog
from launcher.ui.profile_dialog import ProfileDialog


class HiddenLauncher(launcher_app.LauncherApp):
    def _center_window(self):
        self.attributes("-alpha", 0)
        super()._center_window()


@unittest.skipUnless(os.name == "nt", "Windows DPI regression test")
class WindowTests(unittest.TestCase):
    def setUp(self):
        self.addCleanup(set_language, "ru")
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = root = Path(folder.name)
        self.enterContext(patch("launcher.core.config_manager.installed_ram_mb", return_value=16384))
        self.enterContext(patch.object(launcher_app, "ConfigManager", return_value=ConfigManager(root / "config.json")))
        self.enterContext(patch.object(launcher_app, "MINECRAFT_DIR", root / "data"))
        self.enterContext(patch.object(launcher_app, "MODPACKS_DIR", root / "modpacks"))
        self.enterContext(patch.object(launcher_app, "_set_windows_app_id"))
        self.enterContext(patch.object(launcher_app, "SessionStore")).return_value.load.return_value = None
        java = self.enterContext(patch.object(launcher_app, "JavaManager")).return_value
        java.best_for_version.return_value = {"path": "demo", "version": "Java 8", "major": 8}
        self.enterContext(patch.object(launcher_app, "run_game", side_effect=AssertionError("Unexpected launch")))
        self.enterContext(patch.object(launcher_app, "messagebox"))
        self.frames = []

        def hidden_attributes(dialog, *args, **kwargs):
            if len(args) == 2 and args[0] == "-alpha":
                # Record every requested frame, keeping the real test window invisible.
                self.frames.append((args[1], dialog.winfo_ismapped(), dialog.winfo_geometry()))
                args = ("-alpha", 0)
            return tkinter.Toplevel.attributes(dialog, *args, **kwargs)

        self.enterContext(patch.object(LauncherDialog, "attributes", hidden_attributes))
        self.errors = []
        self.enterContext(patch.object(tkinter.Tk, "report_callback_exception",
                                      lambda _, kind, exc, tb: self.errors.append((kind, str(exc)))))
        self.backend = backend = self.enterContext(patch.object(launcher_app, "MinecraftBackend")).return_value
        backend.local_versions.return_value = [{"id": "1.16.5", "type": "release", "installed": True}]
        backend.scan_versions.side_effect = lambda *_: backend.local_versions()
        backend.versions.return_value = [
            {"id": name, "type": "release"} for name in ("1.21.1", "1.21.2", "1.21.3", "1.21.4", "1.21", "1.2.1")
        ]

        def download(_version, callbacks):
            for _ in range(100):
                callbacks["checkCancelled"]()
                time.sleep(0.01)

        backend.install.side_effect = download
        self.app = app = HiddenLauncher()
        app.tk.createcommand("bgerror", lambda text: self.errors.append(("Tcl", text)))
        self.addCleanup(lambda: None if app._destroyed else app.destroy())
        self.addCleanup(ctk.set_window_scaling, 1)
        self.addCleanup(ctk.set_widget_scaling, 1)

        self.process_events(0.3)
        self.enterContext(patch.object(pack_dialog, "loader_versions", return_value=(["1.2-beta", "1.1"], "1.1")))

    def tearDown(self):
        self.assertEqual(self.errors, [])

    def process_events(self, seconds):
        end = time.monotonic() + seconds
        while time.monotonic() < end and not self.app._destroyed:
            self.app.update()
            time.sleep(0.01)

    def open_settings(self):
        self.app.settings_button.invoke()
        dialog = self.app.settings_window
        self.process_events(0.24)
        return dialog

    def test_dialogs_fade_in_at_fixed_position_and_cancel_on_close(self):
        app = self.app
        for button, field in ((app.settings_button, "settings_window"), (app.pack_button, "pack_window")):
            with self.subTest(window=field):
                button.invoke()
                first = getattr(app, field)
                first.update_idletasks()
                first.tk.call(first.protocol("WM_DELETE_WINDOW"))
                self.assertIsNone(app.grab_current())

                self.frames.clear()
                button.invoke()
                dialog = getattr(app, field)
                self.assertIsNot(dialog, first)
                self.assertIs(app.grab_current(), dialog)
                self.assertEqual(self.frames[0][:2], (0, False))
                deadline = time.monotonic() + 2
                while self.frames[-1][0] < 1 and time.monotonic() < deadline:
                    self.process_events(0.02)
                opacity = [value for value, _, _ in self.frames]
                self.assertEqual(opacity[-1], 1.0)
                self.assertEqual(opacity, sorted(opacity))
                self.assertLessEqual(max(b - a for a, b in pairwise(opacity)), 0.21)
                self.assertTrue(all(mapped for _, mapped, _ in self.frames[1:]))
                self.assertEqual(len({position for _, _, position in self.frames[1:]}), 1)
                dialog.tk.call(dialog.protocol("WM_DELETE_WINDOW"))
                self.process_events(0.1)

    def test_profile_dialog_choices_and_nested_settings(self):
        app = self.app
        path = self.root / "config.json"
        version = app.selected_version

        def choose(action, caption="Отдельная папка"):
            parent = app._dialog_parent()
            previous = app.grab_current()
            wait = parent.wait_window

            def respond(dialog):
                try:
                    self.assertIsInstance(dialog, ProfileDialog)
                    self.assertIs(dialog.master, parent)
                    self.assertIs(app.grab_current(), dialog)
                    self.assertEqual(dialog.primary.cget("text"), caption)
                    action(dialog)
                    self.assertFalse(dialog.winfo_exists())
                finally:
                    if dialog.winfo_exists():
                        dialog.destroy()

            def wait_for_response(dialog):
                dialog.after(80, respond, dialog)
                wait(dialog)

            with patch.object(parent, "wait_window", wait_for_response):
                result = app.choose_profile()
            self.assertIs(app.grab_current(), previous)
            return result

        self.assertFalse(choose(lambda d: d.cancel.invoke()))
        self.assertFalse(choose(lambda d: d.event_generate("<Escape>")))
        self.assertFalse(path.exists())
        self.assertTrue(choose(lambda d: d.primary.invoke()))
        self.assertEqual(ConfigManager(path).load()["profiles"], {version: "separate"})

        settings = self.open_settings()
        settings._show_tab("Игра")
        saved = path.read_bytes()
        self.assertFalse(choose(lambda d: d.tk.call(d.protocol("WM_DELETE_WINDOW"))))
        self.assertEqual(path.read_bytes(), saved)
        set_language("en")
        self.assertTrue(choose(lambda d: d.shared.invoke(), "Separate folder"))
        self.assertEqual(ConfigManager(path).load()["profiles"], {version: "shared"})
        app.catalog.local[version]["pack"] = True
        self.assertTrue(choose(lambda d: d.primary.invoke(), "Got it"))
        self.assertEqual(ConfigManager(path).load()["profiles"], {version: "shared"})
        self.assertIs(app.grab_current(), settings)
        self.assertFalse((self.root / "data").exists())

        # Folder changes from the settings form are a draft. The picker above
        # is a separate action shown on first launch.
        settings.destroy()
        del app.catalog.local[version]["pack"]
        set_language("ru")
        settings = self.open_settings()
        settings._show_tab("Игра")
        self.assertEqual(settings.folder_mode.get(), "Общая папка")
        settings.folder_mode.set("Отдельная папка", from_button_callback=True)
        separate = self.root / "data" / "profiles" / version
        self.assertEqual(settings.folder_path.cget("text"), str(separate))
        with patch.object(app, "_open_path") as show_folder:
            settings.folder_button.invoke()
            show_folder.assert_called_once_with(separate, create=True)
        settings.destroy()
        self.assertEqual(ConfigManager(path).load()["profiles"], {version: "shared"})

        settings = self.open_settings()
        settings.folder_mode.set("Отдельная папка", from_button_callback=True)
        writer = ConfigManager(path)
        writer.load()
        writer.save({"nickname": "Alex", "profiles": {"1.20.1": "shared"}})
        settings.save_button.invoke()
        current = ConfigManager(path).load()
        self.assertEqual(current["profiles"], {version: "separate", "1.20.1": "shared"})
        self.assertEqual(current["nickname"], "Alex")

    def test_ram_auto_button_and_manual_slider(self):
        dialog = self.open_settings()
        dialog._show_tab("Игра")
        self.assertTrue(dialog.ram_auto)
        self.assertEqual(dialog.ram_value.cget("text"), "8192 / 16384 МБ")
        self.assertEqual(dialog.ram_slider.cget("to"), 15360)
        dialog._ram_changed(6680)
        self.assertFalse(dialog.ram_auto)
        self.assertEqual(dialog.ram_slider.get(), 6656)
        dialog.save_button.invoke()
        dialog = self.open_settings()
        self.assertFalse(dialog.ram_auto)
        dialog.ram_auto_button.invoke()
        self.assertTrue(dialog.ram_auto)
        self.assertEqual(dialog.ram_slider.get(), 8192)
        dialog.save_button.invoke()
        saved = ConfigManager(self.root / "config.json").load()
        self.assertEqual((saved["ram_auto"], saved["ram_mb"]), (True, 8192))

    def test_language_tabs_and_switch_back(self):
        app = self.app
        dialog = self.open_settings()
        self.assertTrue(dialog.launcher_page.winfo_viewable())
        self.assertFalse(dialog.game_page.winfo_viewable())
        dialog.language.set("English")
        dialog.destroy()
        self.assertEqual(app.play_button.cget("text"), "Играть")
        self.assertFalse((self.root / "config.json").exists())

        dialog = self.open_settings()
        dialog.language.set("English")
        dialog.snapshots_switch.select()
        dialog._show_tab("Игра")
        self.process_events(0.08)
        self.assertTrue(dialog.folder_button.winfo_viewable())
        self.assertFalse(dialog.language.winfo_viewable())
        dialog._ram_changed(6656)
        dialog.save_button.invoke()
        self.process_events(0.1)
        saved = ConfigManager(self.root / "config.json").load()
        self.assertEqual((saved["language"], saved["ram_mb"], saved["show_snapshots"]), ("en", 6656, True))
        self.assertEqual(app.play_button.cget("text"), "Play")
        self.assertEqual(app.pack_button.cget("text"), "+")
        self.assertEqual(app.dropdown.hint.cget("text"), "Search versions…")
        dialog = self.open_settings()
        self.assertEqual(dialog.tabs.get(), "Launcher")
        self.assertEqual(dialog.language.get(), "English")
        self.assertEqual(dialog.account_mode.get(), "Offline")
        self.assertEqual(dialog.ram_value.cget("text"), "6656 / 16384 MB")
        dialog.open_login()
        self.assertEqual(dialog.login_panel.submit.cget("text"), "Sign in")
        dialog.close_login()
        dialog.destroy()
        app.pack_button.invoke()
        pack = app.pack_window
        self.process_events(0.26)
        self.assertEqual(pack.heading.cget("text"), "Create modpack")
        self.assertEqual(pack.modes["stable"].cget("text"), "Stable")
        pack.close()
        dialog = self.open_settings()
        dialog.language.set("Русский")
        dialog.save_button.invoke()
        self.assertEqual(app.play_button.cget("text"), "Играть")
        self.assertEqual(app.config_data["language"], "ru")

    def test_compact_controls_and_reopen_on_selected_version(self):
        app = self.app
        self.assertEqual(app.pack_button.cget("text"), "+")
        self.assertFalse(hasattr(app, "folder_label"))
        self.assertIn(app.config_data["nickname"], app.account_label.cget("text"))
        for widget, size in ((app.version_button, (220, 42)), (app.pack_button, (46, 42)),
                             (app.play_button, (280, 52))):
            self.assertEqual((widget.cget("width"), widget.cget("height")), size)
        versions = ["26.4.1", "26.4", "26.3", "26.2", "26.1.2", "1.21.8", "1.21.7", "1.21.6", "1.21.5"]
        app._catalog_loaded(app.catalog, False, [{"id": v, "type": "release"} for v in versions], False)
        menu = app.dropdown
        app.version_button.invoke()
        menu.search_variable.set("1.21.7")
        menu.row_buttons[0].invoke()
        self.assertEqual(app.version_button.cget("text"), "1.21.7")
        app.version_button.invoke()
        self.process_events(0.05)
        self.assertEqual([row.cget("text") for row in menu.row_buttons], versions[4:9])
        self.assertEqual([i for i, row in enumerate(menu.row_buttons) if row.cget("fg_color") == "#291B45"], [2])
        self.assertTrue(menu.row_buttons[2].winfo_viewable())
        menu._select_first_match(None)
        self.assertEqual(app.selected_version, "1.21.7")

    def test_scale_search_and_close_during_install(self):
        app, root, process_events = self.app, self.root, self.process_events
        self.assertEqual(app.play_button.cget("text"), "Играть")
        app.catalog = launcher_app.VersionCatalog()
        app.selected_version = ""
        app._catalog_loaded(app.catalog, False, self.backend.versions.return_value, False)
        app._catalog_loaded(app.catalog, True, self.backend.local_versions.return_value, False)
        self.assertEqual(app.selected_version, "1.16.5")
        self.assertEqual(app.play_button.cget("text"), "Играть")
        focus = app._w
        for button in (app.version_button, app.pack_button, app.play_button, app.settings_button):
            focus = app.tk.call("tk_focusNext", focus)
            self.assertEqual(str(focus), str(button))
            self.assertTrue(tkinter.Frame.bind(button, "<Return>"))
            self.assertTrue(tkinter.Frame.bind(button, "<space>"))
        app.select_version(app.dropdown.items[0]["id"])
        app.dropdown.open()
        app.dropdown._move(5)
        self.assertGreater(app.dropdown.start_index, 0)
        app.dropdown._move(-1)
        self.assertEqual(app.dropdown.cursor, 4)
        selected = app.dropdown.visible_items[4]["id"]
        app.dropdown._select_first_match(None)
        self.assertEqual(app.selected_version, selected)
        app.select_version("1.16.5")

        def check_version_row():
            version, plus, play = app.version_button, app.pack_button, app.play_button
            self.assertEqual(version.winfo_rooty(), plus.winfo_rooty())
            self.assertEqual(version.winfo_height(), plus.winfo_height())
            self.assertLess(version.winfo_rootx() + version.winfo_width(), plus.winfo_rootx())
            self.assertLessEqual(abs(version.winfo_rootx() - play.winfo_rootx()), 1)
            self.assertLessEqual(abs(plus.winfo_rootx() + plus.winfo_width()
                                     - play.winfo_rootx() - play.winfo_width()), 1)
            self.assertLess(plus.winfo_rooty() + plus.winfo_height(), play.winfo_rooty())
            self.assertGreater(app.settings_button.winfo_rooty(), play.winfo_rooty())

        check_version_row()
        messages = self.enterContext(patch.object(pack_dialog, "messagebox"))

        def open_dialog():
            app.pack_button.invoke()
            dialog = app.pack_window
            process_events(0.28)
            self.assertEqual(dialog.version, "1.1")
            self.assertFalse(dialog.extras.winfo_ismapped())
            self.assertFalse(dialog.version_button.winfo_ismapped())
            self.assertFalse(dialog.menu.is_open)
            return dialog

        dialog = open_dialog()
        local_mod = root / "local.jar"
        with ZipFile(local_mod, "w") as jar:
            jar.writestr("fabric.mod.json", "{}")
        with patch.object(pack_dialog.filedialog, "askopenfilenames", return_value=(str(local_mod),)):
            dialog.mod_pick.invoke()
            dialog.mod_pick.invoke()
            self.assertEqual(dialog.mods, (local_mod,))
            dialog.loaders["vanilla"].invoke()
            self.assertEqual(dialog.create_button.cget("state"), "disabled")
            dialog.mod_clear.invoke()
            self.assertEqual(dialog.create_button.cget("state"), "normal")
            dialog.loaders["fabric"].invoke()
            dialog.mod_pick.invoke()
            process_events(0.12)
        dialog._shuffle()
        dialog._decorate()
        long_name = "Проверка длинного названия сборки для главного окна"
        dialog.name.insert(0, long_name)
        dialog.modes["latest"].invoke()
        process_events(0.05)
        self.assertEqual(dialog.version, "1.2-beta")
        self.assertFalse(dialog.version_button.winfo_ismapped())
        self.assertFalse(dialog.menu.is_open)
        dialog.modes["other"].invoke()
        process_events(0.05)
        self.assertTrue(dialog.version_button.winfo_ismapped())
        self.assertFalse(dialog.menu.is_open)
        self.assertFalse(dialog.menu.overlay.winfo_ismapped())
        dialog.version_button.invoke()
        self.assertTrue(dialog.menu.is_open)
        dialog.menu.search_variable.set("1.1")
        dialog.menu._select_first_match(None)
        self.assertEqual(dialog.version, "1.1")
        self.assertFalse(dialog.menu.is_open)
        dialog.modes["latest"].invoke()
        process_events(0.05)
        self.assertFalse(dialog.version_button.winfo_ismapped())
        dialog.create_button.invoke()
        process_events(0.35)
        self.assertIsNone(app.pack_window)
        item = app.catalog.local[app.selected_version]
        self.assertEqual(item["pack"].name, long_name)
        self.assertEqual(item["pack"].version, "1.2-beta")
        self.assertEqual((item["folder"] / "mods" / local_mod.name).read_bytes(), local_mod.read_bytes())
        self.assertTrue(app.version_button.cget("text").endswith("…"))
        check_version_row()
        self.assertIsNotNone(app.version_button.cget("image"))
        app.select_version("1.16.5")
        self.assertIsNone(app.version_button.cget("image"))
        archive = root / "test.mrpack"
        with ZipFile(archive, "w") as out:
            out.writestr("modrinth.index.json", json.dumps({
                "name": "Импорт", "game": "minecraft", "formatVersion": 1,
                "dependencies": {"minecraft": "1.21", "neoforge": "21.0.1-beta"}, "files": [],
            }))
            out.writestr("overrides/options.txt", "ftx")
        dialog = open_dialog()
        dialog.loaders["vanilla"].invoke()
        self.assertEqual(dialog.create_button.cget("state"), "normal")
        self.assertFalse(dialog.version_button.winfo_ismapped())
        dialog.name.insert(0, "Черновик")
        with patch.object(pack_dialog.filedialog, "askopenfilename", return_value=str(archive)):
            dialog.import_button.invoke()
            process_events(0.2)
            dialog._back()
            process_events(0.08)
            self.assertTrue(dialog.mode_row.winfo_ismapped())
            self.assertEqual(dialog.name.get(), "Черновик")
            dialog.import_button.invoke()
            process_events(0.2)
        self.assertFalse(dialog.mode_row.winfo_ismapped())
        self.assertFalse(dialog.version_button.winfo_ismapped())
        self.assertTrue(dialog.extras.winfo_ismapped())
        self.assertIn("21.0.1-beta", dialog.version_caption.cget("text"))
        self.assertEqual(dialog.name.get(), "Импорт")
        self.assertEqual(dialog.game_button.cget("state"), "disabled")
        dialog.create_button.invoke()
        process_events(0.35)
        self.assertIsNone(app.pack_window)
        self.assertEqual(len(app.pack_store.entries()), 2)
        self.assertEqual((app._game_folder(app.selected_version) / "options.txt").read_bytes(), b"ftx")
        app.dropdown.open()
        app.dropdown.search_variable.set("провер")
        app.dropdown._select_first_match(None)
        self.assertEqual(app.selected_version, item["id"])
        messages.showerror.assert_not_called()
        app.select_version("1.16.5")
        for scale in (1, 1.25, 1.5, 1.75):
            with self.subTest(scale=scale):
                ctk.set_widget_scaling(scale)
                ctk.set_window_scaling(scale)
                process_events(0.35)
                check_version_row()
                dialog = open_dialog()

                def positions(window):
                    return [(button.winfo_rootx(), button.winfo_rooty(), button.winfo_width(), button.winfo_height(),
                             button.cget("text")) for button in (*window.loaders.values(), *window.modes.values())]

                initial = positions(dialog)
                for loader in ("neoforge", "forge", "quilt", "vanilla", "fabric"):
                    dialog.loaders[loader].invoke()
                    dialog.update_idletasks()
                    self.assertEqual(positions(dialog), initial)
                    process_events(0.065)
                    self.assertEqual(positions(dialog), initial)
                    self.assertTrue(dialog.loaders[loader].mark.winfo_ismapped())
                dialog.modes["other"].invoke()
                process_events(0.06)
                self.assertEqual(positions(dialog), initial)
                self.assertTrue(dialog.version_button.winfo_ismapped())
                self.assertFalse(dialog.menu.is_open)
                self.assertLess(dialog.version_button.winfo_rooty() + dialog.version_button.winfo_height(),
                                dialog.create_button.winfo_rooty())
                dialog.version_button.invoke()
                self.assertTrue(dialog.menu.is_open)
                dialog.modes["stable"].invoke()
                process_events(0.05)
                self.assertFalse(dialog.version_button.winfo_ismapped())
                self.assertFalse(dialog.menu.is_open)
                self.assertEqual(dialog.version, "1.1")
                dialog.game_button.invoke()
                process_events(0.07)
                dropdown = dialog.games.overlay
                self.assertGreaterEqual(dropdown.winfo_rooty(), dialog.winfo_rooty())
                self.assertLessEqual(dropdown.winfo_rooty() + dropdown.winfo_height(),
                                     dialog.winfo_rooty() + dialog.winfo_height())
                dialog.close()
                app.dropdown.open()
                process_events(0.1)
                menu = app.dropdown.overlay
                last = app.dropdown.row_buttons[-1]
                self.assertLessEqual(abs(menu.winfo_rootx() - app.version_button.winfo_rootx()), 1)
                self.assertLessEqual(abs(menu.winfo_width() - app.version_button.winfo_width()), 2)
                self.assertGreaterEqual(menu.winfo_rooty(), app.winfo_rooty())
                self.assertLessEqual(menu.winfo_rooty() + menu.winfo_height(), app.winfo_rooty() + app.winfo_height())
                self.assertLessEqual(last.winfo_rooty() + last.winfo_height(), menu.winfo_rooty() + menu.winfo_height())
                app.dropdown.search_variable.set("1.21")
                app.dropdown._select_first_match(None)
                self.assertEqual(app.selected_version, "1.21")

        app.start_game_action()
        app._close()
        process_events(0.5)
        self.backend.install.assert_called_once()
        self.assertTrue(app._destroyed)
