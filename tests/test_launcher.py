"""Exercise the Tk coordinator with a synchronous worker and no game or real user data."""
import json
import logging
import queue
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch

from launcher.auth.ely_store import SessionStore
from launcher.core import catalog_service, launch_service
from launcher.core.catalog_service import CatalogService
from launcher.core.config_manager import ConfigManager
from launcher.core.launch_tasks import Cancelled, GameExit, Progress, run_game
from launcher.core.modpacks import Pack, PackStore
from launcher.core.version_catalog import VersionCatalog
from launcher.ui import app as launcher_app
from launcher.ui.app import LauncherApp


class Worker:
    def __init__(self, target, **_kwargs):
        self.start = target


class TempTest(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.path = self.root / "config.json"
        self.enterContext(patch("launcher.core.config_manager.installed_ram_mb", return_value=16384))
        self.config = ConfigManager(self.path)


class SettingsFilesTests(TempTest):
    def test_auto_ram_tracks_installed_memory_across_restarts(self):
        for gb in (2, 4, 8, 12, 16, 32, 64, 128):
            with self.subTest(gb=gb), patch("launcher.core.config_manager.installed_ram_mb", return_value=gb * 1024):
                config = ConfigManager(self.path)
                values = config.load()
                self.assertTrue(values["ram_auto"])
                self.assertEqual(values["ram_mb"], gb * 512)
                self.assertEqual(config.ram.maximum_mb, (gb - 1) * 1024)
                config.save({"language": "en"})

    def test_legacy_ram_and_explicit_manual_values(self):
        self.path.write_bytes(b'{"ram_mb":4096}')
        self.assertEqual(self.config.load()["ram_mb"], 8192)
        self.assertEqual(self.path.read_bytes(), b'{"ram_mb":4096}')
        self.path.write_bytes(b'{"ram_mb":6656}')
        self.assertFalse(self.config.load()["ram_auto"])
        self.assertEqual(self.config.save({"language": "en"})["ram_mb"], 6656)
        self.assertEqual(self.config.save({"ram_mb": 99999})["ram_mb"], 15360)
        self.config.save({"ram_mb": 4096})
        self.assertEqual(ConfigManager(self.path).load()["ram_mb"], 4096)
        self.assertEqual(self.config.save({"ram_auto": True})["ram_mb"], 8192)

    def test_unknown_ram_falls_back_until_next_detection(self):
        with patch("launcher.core.config_manager.installed_ram_mb", return_value=None):
            config = ConfigManager(self.path)
            self.assertEqual(config.load()["ram_mb"], 4096)
            config.save({"nickname": "Player"})
        self.assertEqual(self.config.load()["ram_mb"], 8192)

    def test_read_and_save_repair_with_backup(self):
        damaged = b"\xffbroken"
        self.path.write_bytes(damaged)
        self.assertEqual(self.config.load()["nickname"], "Player")
        self.assertTrue(self.config.warning)
        self.assertEqual(self.path.read_bytes(), damaged)
        self.config.save({"nickname": "NewName"})
        self.assertEqual(next(self.root.glob("config-*.bak")).read_bytes(), damaged)
        self.assertEqual(ConfigManager(self.path).load()["nickname"], "NewName")

    def test_invalid_value_types_and_unicode(self):
        self.path.write_bytes(b'{"java_path":null,"ram_mb":1e999,"show_snapshots":"false","profiles":[]}')
        values = self.config.load()
        self.assertFalse(values["show_snapshots"])
        self.assertEqual(values["ram_mb"], 8192)
        self.assertEqual(values["java_path"], "")
        self.assertEqual(values["profiles"], {})
        for name in ["", "Игрок", "two words", "x" * 17]:
            with self.assertRaises(ValueError):
                ConfigManager.validate_nickname(name)

    def test_atomic_save_failure_retains_valid_settings(self):
        self.config.save({"nickname": "Before"})
        with patch("launcher.core.file_storage.os.replace", side_effect=PermissionError), self.assertRaises(PermissionError):
            self.config.save({"nickname": "After"})
        self.assertEqual(json.loads(self.path.read_bytes())["nickname"], "Before")
        self.assertEqual(self.config.save({})["nickname"], "Before")
        self.assertEqual(list(self.root.iterdir()), [self.path])

    def test_missing_and_unreadable_saved_login_are_distinct(self):
        store = SessionStore()
        store.path = self.root / "synthetic.dat"
        self.assertIsNone(store.load())
        store.path.write_bytes(b"bad data")
        with patch("launcher.auth.ely_store._dpapi", side_effect=OSError), self.assertRaises(OSError):
            store.load()


class TaskTests(TempTest):
    def test_progress_limits_reset_and_cancel(self):
        task = Progress()
        task.maximum(56)
        task.progress(57)
        self.assertEqual(task.snapshot()[1], 100)
        task.maximum(40)
        self.assertEqual(task.snapshot()[1], 0)
        task.progress(-1)
        self.assertEqual(task.snapshot()[1], 0)
        self.assertTrue(task.cancel())
        with self.assertRaises(Cancelled):
            task.begin_launch()
        other = Progress()
        other.begin_launch()
        self.assertFalse(other.cancel())

    def test_nonzero_exit_and_only_the_current_log(self):
        log = self.root / "logs" / "latest.log"
        log.parent.mkdir()
        log.write_text("Old log")
        with patch("launcher.core.launch_tasks.subprocess.Popen") as create:
            process = create.return_value
            process.wait.return_value = 1
            with self.assertRaises(GameExit) as err:
                run_game(["dummy"], self.root, Mock())
            self.assertIsNone(err.exception.log)
            log.unlink()
            with self.assertRaisesRegex(GameExit, "нехватки памяти") as err:
                run_game(["dummy"], self.root, lambda: log.write_text("java.lang.OutOfMemoryError"))
            self.assertEqual(err.exception.log, log)
            process.wait.return_value = 0
            run_game(["dummy"], self.root, Mock())


class LauncherTests(TempTest):
    def setUp(self):
        super().setUp()
        self.enterContext(patch.object(launcher_app, "MINECRAFT_DIR", self.root))
        self.enterContext(patch.object(launcher_app.threading, "Thread", Worker))
        self.messages = self.enterContext(patch.object(launcher_app, "messagebox"))
        self.ask_profile = self.enterContext(patch.object(launcher_app, "ask_profile"))
        self.run_game = self.enterContext(patch.object(launcher_app, "run_game"))
        self.enterContext(patch.object(launcher_app, "log", logging.getLogger("test-ftx")))
        self.enterContext(patch.object(launcher_app.log, "disabled", True))
        self.enterContext(patch.object(catalog_service, "log", launcher_app.log))
        self.app = app = object.__new__(LauncherApp)
        app._queue = queue.SimpleQueue()
        app._task = None
        app._running = app._closing = app._destroyed = app._session_only = False
        app.selected_version = ""
        app.config_manager = self.config
        app.config_data = self.config.load()
        app.ely_session = app.settings_window = app.pack_window = None
        app.pack_store = PackStore(self.root / "modpacks")
        app.catalog = VersionCatalog()
        for name in ("after", "winfo_exists", "backend", "java_manager", "play_button", "version_button",
                     "settings_button", "account_label", "progress", "status_label", "dropdown", "session_store",
                     "iconify", "deiconify", "pack_button", "pack_hint"):
            setattr(app, name, Mock())
        app.backend.scan_versions.side_effect = lambda *_: app.backend.local_versions()
        app.backend.local_versions.return_value = [
            {"id": "local", "type": "release", "installed": True},
            {"id": "broken", "type": "release", "broken": True},
        ]
        app.backend.versions.return_value = [
            {"id": "other", "type": "release"},
            {"id": "preview", "type": "snapshot"},
        ]
        app.java_manager.ensure_for_version.return_value = {"path": "dummy"}
        app.java_manager.best_for_version.return_value = {"path": "dummy"}
        app.scanner = CatalogService(app.backend, app.java_manager, app.pack_store, app.post,
                                     app._catalog_loaded, app._migration_warning)
        app.launcher = launch_service.LaunchService(app.backend, app.java_manager, app.pack_store, self.run_game)
        app.version_button.cget.return_value.measure.side_effect = len

    def load(self):
        self.app._load_versions_async()
        self.app._drain_queue()

    def test_pack_selection_restart_and_launch_are_separate_from_vanilla(self):
        app = self.app
        self.load()
        pack = Pack("Сборка", "1.21.4", "fabric", "0.20.1")
        uid = app.pack_store.create(pack, b"", Progress())
        app.pack_created(uid)
        app.selected_version = ""
        self.load()
        self.assertEqual(app.selected_version, uid)
        self.assertEqual(app.version_button.configure.call_args.kwargs["text"], pack.label)
        self.assertNotIn(uid, {v["id"] for v in app.catalog.items(False, True)})
        self.assertEqual(app.play_button.configure.call_args.kwargs["text"], "Подготовить сборку")
        folder = app.pack_store.entries()[0]["folder"]
        backend = Mock()
        with patch.object(launch_service, "prepare_pack", return_value=(backend, "loader-id", "java")) as prepare:
            app.start_game_action()
            app._drain_queue()
            self.assertEqual(prepare.call_args.args[:3], (pack, self.root / "modpacks/.runtime", ""))
        self.run_game.assert_not_called()
        with patch("launcher.core.catalog_service.PackRuntime.ready", return_value=True), \
                patch.object(launch_service.PackRuntime, "local", return_value=(backend, "loader-id", "java")):
            self.load()
            self.assertEqual(app.catalog.items(False, True)[0]["id"], uid)
            self.assertEqual(app.play_button.configure.call_args.kwargs["text"], "Играть")
            app.start_game_action()
            app._drain_queue()
        self.ask_profile.assert_not_called()
        app.backend.command.assert_not_called()
        app.backend.install.assert_not_called()
        backend.command.assert_called_once_with("loader-id", "Player", 8192, "java", None, folder,
                                                native_version="1.21.4")
        self.assertEqual(self.run_game.call_args.args[:2], (backend.command.return_value, folder))
        self.assertEqual(app.config_data["profiles"], {})

    def test_offline_selection_and_startup_never_save_preferences(self):
        app = self.app
        app.backend.versions.side_effect = ConnectionError
        app._load_versions_async()
        app.start_game_action()
        app.backend.install.assert_not_called()
        self.assertEqual(app.play_button.configure.call_args.kwargs["state"], "disabled")
        app._drain_queue()
        self.assertEqual(app.selected_version, "local")
        self.assertEqual(app.play_button.configure.call_args.kwargs["text"], "Играть")
        app.status_label.grid.assert_called_once()
        self.assertFalse(self.path.exists())
        app.select_version("broken")
        self.assertEqual(app.play_button.configure.call_args.kwargs["text"], "Восстановить")

    def test_pack_survives_catalog_errors(self):
        app = self.app
        uid = app.pack_store.create(Pack("Local", "1.21"), b"", Progress())
        app.backend.local_versions.side_effect = OSError
        app.backend.versions.side_effect = ConnectionError
        self.load()
        self.assertEqual(app.selected_version, uid)
        self.assertEqual(app.play_button.configure.call_args.kwargs["text"], "Подготовить сборку")

    def test_filters_and_stale_or_late_response(self):
        app = self.app
        old = app.catalog
        self.load()
        app._catalog_loaded(old, True, [], False)
        self.assertIn("local", app.catalog.local)
        app.save_settings({"show_snapshots": True})
        self.assertEqual(len(app.dropdown.set_items.call_args.args[0]), 4)
        app.save_settings({"show_installed_only": True})
        self.assertEqual([item["id"] for item in app.dropdown.set_items.call_args.args[0]], ["local"])
        app._task = Progress()
        app.play_button.configure.reset_mock()
        app._catalog_loaded(app.catalog, False, [], True)
        app.play_button.configure.assert_not_called()

    def test_empty_catalog_resets_selection_and_allows_retry(self):
        self.load()
        app = self.app
        app.backend.local_versions.return_value = []
        app.backend.versions.side_effect = ConnectionError
        self.load()
        self.assertEqual(app.selected_version, "")
        self.assertEqual(app.play_button.configure.call_args.kwargs["text"], "Повторить")
        app.backend.versions.side_effect = None
        app.start_game_action()
        app._drain_queue()
        self.assertEqual(app.selected_version, "other")

    def test_save_failure_does_not_commit_selection_or_login(self):
        self.load()
        app = self.app
        with patch.object(self.config, "save", side_effect=PermissionError):
            app.select_version("other")
            self.assertEqual(app.selected_version, "local")
            self.assertFalse(app.sign_in(Mock(), True))
            self.assertFalse(app.save_settings({"language": "en"}))
            self.assertIsNone(app.ely_session)
            self.assertFalse(app.sign_out())
            app.session_store.clear.assert_not_called()

    def test_choosing_profile_does_not_move_or_copy_existing_worlds(self):
        self.load()
        app = self.app
        saved = self.root / "saves" / "example" / "level.dat"
        saved.parent.mkdir(parents=True)
        saved.write_bytes(b"unchanged")
        self.ask_profile.side_effect = [None, True, False]
        app.start_game_action()
        self.run_game.assert_not_called()
        self.assertFalse(self.path.exists())
        app.start_game_action()
        app._drain_queue()
        profile = self.root / "profiles" / "local"
        self.assertEqual(self.run_game.call_args.args[1], profile)
        self.assertEqual(app.backend.command.call_args.args[-1], profile)
        self.assertFalse((profile / "saves").exists())
        self.assertTrue(app.choose_profile())
        self.assertEqual(app._game_folder("local"), self.root)
        self.assertEqual(saved.read_bytes(), b"unchanged")

    def test_install_click_never_launches_and_failed_preflight_never_repairs_silently(self):
        self.load()
        app = self.app
        app.select_version("other")
        app.start_game_action()
        app._drain_queue()
        app.backend.install.assert_called_once()
        self.run_game.assert_not_called()
        app.select_version("local")
        app.backend.installed.return_value = False
        self.ask_profile.return_value = False
        app.start_game_action()
        app._drain_queue()
        app.backend.install.assert_called_once()
        self.run_game.assert_not_called()
        self.messages.showerror.assert_called_once()

    def test_offline_crash_restores_controls_and_shows_exit_code(self):
        self.load()
        self.ask_profile.return_value = True

        def crash(_command, _folder, started):
            started()
            raise GameExit(7, None)

        self.run_game.side_effect = crash
        self.app.start_game_action()
        self.app._drain_queue()
        self.app.deiconify.assert_called_once()
        self.assertIn("7", self.messages.showerror.call_args.args[1])
        self.assertEqual(self.app.play_button.configure.call_args.kwargs["state"], "normal")
        self.assertIsNone(self.app._task)
