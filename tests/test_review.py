"""Regressions from the FTX review, using isolated storage, mocked HTTP and hidden Tk windows."""
from __future__ import annotations

import json
import os
import threading
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch
from zipfile import ZipFile

import customtkinter as ctk
import requests

from launcher.core.config_manager import ConfigManager
from launcher.core.java_manager import JavaManager
from launcher.core.launch_service import LaunchRequest, LaunchService
from launcher.core.launch_tasks import Progress
from launcher.core.modpacks import Pack, PackStore, read_mrpack
from launcher.core.version_catalog import LaunchAction, VersionCatalog
from launcher.downloads import loaders, runtime_download
from launcher.ui.launcher_theme import LauncherDialog
from tests import test_backend, test_launcher, test_window


class Review(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))
        self.enterContext(patch("requests.sessions.Session.request", side_effect=AssertionError("HTTP disabled")))
        self.enterContext(patch("launcher.core.config_manager.installed_ram_mb", return_value=16384))

    def fixture(self, cls):
        case = cls()
        self.addCleanup(case.doCleanups)
        case.setUp()
        return case

    def test_two_config_writers(self):
        """Выбор другой версии во втором окне сохраняет ник и папку из первого окна."""
        path = self.root / "config.json"
        first, second = ConfigManager(path), ConfigManager(path)
        first.load()
        second.load()
        first.save({"nickname": "Steve", "profiles": {"1.21": "separate"}})
        second.save({"last_version": "1.20.1"})
        disk = ConfigManager(path).load()
        self.assertEqual((disk["nickname"], disk["profiles"], disk["last_version"]),
                         ("Steve", {"1.21": "separate"}, "1.20.1"))

    def test_fresh_pack_is_not_ready(self):
        """Новая сборка на чистой машине не обещает немедленный запуск."""
        store = PackStore(self.root / "packs")
        pack = Pack("Fresh", "test")
        uid = store.create(pack, b"", Progress())
        catalog = VersionCatalog()
        catalog.set_local(store.entries())
        catalog.set_remote([])
        self.assertFalse(store.runtime.exists())
        self.assertEqual(catalog.decision(uid, False), LaunchAction.PREPARE_PACK)
        self.assertEqual(catalog.items(False, True), [])
        choice = catalog.choice([], uid, uid, installed_only=True, needs_login=False)
        self.assertEqual(choice.action, LaunchAction.SHOW_ALL)
        self.assertEqual(catalog.choice(catalog.items(False, False), uid, "", False, False).version, uid)

        # Exercise the actual installer, command builder and preflight against the
        # synthetic HTTP distribution. Only Java itself and process start are mocked.
        case = self.fixture(test_backend.BackendTests)
        process = Mock()
        service = LaunchService(case.backend, JavaManager(case.root), store, process)
        folder = catalog.local[uid]["folder"]

        def run_action():
            request = LaunchRequest(catalog.decision(uid, False), uid, folder, pack, "manual",
                                    "Player", 2048, None)
            service.execute(request, Progress(), Mock(), Mock())

        with patch.object(JavaManager, "probe", return_value={"major": 17, "version": "Java 17", "path": "manual"}):
            run_action()
            process.assert_not_called()
            catalog.local[uid]["installed"] = loaders.PackRuntime(store.runtime, "manual").ready(pack)
            self.assertEqual(catalog.decision(uid, False), LaunchAction.PLAY)
            case.get.reset_mock()
            run_action()
            case.get.assert_not_called()
            process.assert_called_once()
            command, cwd, _ = process.call_args.args
            self.assertEqual((cwd, command[0]), (folder, "manual"))
            self.assertEqual(command[command.index("--gameDir") + 1], str(folder))

    def test_changed_override(self):
        """Импорт не должен незаметно брать другие данные после предпросмотра."""
        path = self.root / "sample.mrpack"
        index = {"game": "minecraft", "name": "Demo", "formatVersion": 1,
                 "dependencies": {"minecraft": "1.21.1"}, "files": []}

        def write(value):
            with ZipFile(path, "w") as zf:
                zf.writestr("modrinth.index.json", json.dumps(index))
                zf.writestr("overrides/options.txt", value)

        write(b"old")
        draft = read_mrpack(path)
        write(b"new")
        store = PackStore(self.root / "packs")
        try:
            store.create(draft.pack, b"", Progress(), archive=draft)
        except ValueError:
            self.assertFalse(store.entries())
        else:
            installed = store.entries()[0]["folder"]
            self.assertEqual((installed / "options.txt").read_bytes(), b"old")

    def test_duplicate_id_does_not_pick_a_world_silently(self):
        """Две папки с одним ID должны быть различимы или давать явный конфликт."""
        store = PackStore(self.root / "packs")
        for name in ("original", "copy"):
            folder = store.root / name
            (folder / "game").mkdir(parents=True)
            (folder / "pack.json").write_text(json.dumps({
                "id": "a" * 32, "name": "Pack", "game": "1.21.1"
            }), encoding="utf-8")
        catalog = VersionCatalog()
        catalog.set_local(store.entries())
        old = "pack:" + "a" * 32
        self.assertEqual(len(catalog.local), 2)
        self.assertNotIn(old, catalog.local)
        self.assertTrue(catalog.notice)
        self.assertEqual(catalog.select(catalog.items(False, False), old, ""), "")
        for uid in catalog.local:
            self.assertEqual(catalog.decision(uid, False), LaunchAction.RESOLVE)
        target = store.root / "copy/game"
        world = target / "saves/Demo/level.dat"
        world.parent.mkdir(parents=True)
        world.write_bytes(b"existing world")
        new = store.reassign_id(target)
        catalog.set_local(store.entries())
        self.assertFalse(catalog.conflicts)
        self.assertNotEqual(new, old)
        self.assertEqual(catalog.local[new]["folder"], target)
        self.assertEqual(catalog.local[old]["folder"], store.root / "original/game")
        self.assertEqual(world.read_bytes(), b"existing world")
        (target.parent / "pack.json").write_bytes(b"{")
        catalog.set_local(store.entries())
        invalid = next(item for item in catalog.local.values() if item.get("issue") == "invalid")
        self.assertEqual(catalog.decision(invalid["id"], False), LaunchAction.OPEN_FOLDER)
        self.assertEqual(catalog.select(catalog.items(False, False), new, ""), "")

    def test_damaged_game_args_are_repairable(self):
        """Ошибочные аргументы нельзя оставлять в цикле «Играть» и KeyError."""
        case = self.fixture(test_backend.BackendTests)
        case.install()
        case.data["arguments"]["game"] = [{}]
        case.manifest.write_text(json.dumps(case.data), encoding="utf-8")
        if case.backend.installed("test"):
            try:
                case.backend.command("test", "Player", 2048, "java")
            except (KeyError, TypeError, ValueError) as e:
                self.fail(f"installed=True, формирование команды вызвало {e!r}")
            self.fail("Повреждённый аргумент принят при проверке")
        catalog = VersionCatalog()
        catalog.set_local(case.backend.local_versions())
        self.assertEqual(catalog.decision("test", False), LaunchAction.REPAIR)
        case.install()
        self.assertTrue(case.backend.installed("test"))
        self.assertIn("Game", case.backend.command("test", "Player", 2048, "java"))

    def test_manual_java_does_not_need_runtime_server(self):
        """При доступной ручной Java первый запуск не требует сервера встроенной JVM."""
        case = self.fixture(test_backend.BackendTests)
        case.data["javaVersion"] = {"component": "runtime-test", "majorVersion": 21}
        case.publish()
        with patch.object(runtime_download, "install_jvm_runtime", side_effect=requests.Timeout) as install, \
                patch.object(loaders.JavaManager, "ensure_for_version", return_value={"path": "manual"}) as choose:
            try:
                loaders.prepare_pack(Pack("Demo", "test"), case.root, "manual", Progress())
            except requests.Timeout:
                self.fail(f"Вызовов загрузчика JVM {install.call_count}, выбора Java {choose.call_count}, "
                          f"готовность игры {case.backend.installed('test')}")
            self.assertFalse(install.called)
            self.assertEqual(choose.call_args.args[1], "manual")

    def test_forge_missing_library_is_not_ready(self):
        """После потери библиотеки маркер не должен отменять восстановление."""
        pack = Pack("Demo", "1.20.1", "forge", "47.4.7")
        target = "1.20.1-forge-47.4.7"
        path = self.root / "versions" / target / (target + ".json")
        path.parent.mkdir(parents=True)
        path.write_text(json.dumps({"id": target, "mainClass": "Main", "inheritsFrom": pack.game,
                                    "libraries": [{"name": "example:required:1"}]}), encoding="utf-8")
        path.with_suffix(".installed").touch()
        with patch.object(loaders.subprocess, "Popen") as spawn:
            child = spawn.return_value.__enter__.return_value
            child.poll.return_value = child.returncode = 0
            loaders._install_forge(pack, self.root, "dummy", path, Progress())
            self.assertTrue(spawn.called, "Нет каталога libraries, установщик не вызван")
            self.assertFalse(path.with_suffix(".installed").exists())

    def test_retry_after_invalid_http_200(self):
        """Повтор после некорректного JSON получает исправленный ответ."""
        cached = getattr(loaders._metadata, "cache_clear", lambda: None)
        cached()
        self.addCleanup(cached)
        good = b'[{"loader":{"version":"1.0","stable":true}}]'
        with patch.object(loaders.requests, "get", side_effect=[
            test_backend.response(b"{"), test_backend.response(good)
        ]) as get:
            try:
                loaders.loader_versions("fabric", "1.21.1")
            except ValueError:
                pass
            try:
                versions, stable = loaders.loader_versions("fabric", "1.21.1")
            except ValueError:
                self.fail(f"Второй вызов снова вернул битый JSON, запросов {get.call_count}")
            self.assertEqual((versions, stable), (["1.0"], "1.0"))
            self.assertEqual(get.call_count, 2)

    def test_temporary_config_read_failure(self):
        """После возврата доступа можно запускать локальную игру без перезапуска FTX."""
        case = self.fixture(test_launcher.LauncherTests)
        app = case.app
        case.path.write_text('{"nickname":"Steve"}', encoding="utf-8")
        with patch.object(Path, "read_bytes", side_effect=PermissionError):
            app.config_data = app.config_manager.load()
        case.ask_profile.return_value = True
        case.load()
        app.start_game_action()
        app._drain_queue()
        self.assertTrue(case.run_game.called, "Чтение уже доступно, запуск заблокирован")
        self.assertEqual(app.backend.command.call_args.args[1], "Steve")
        self.assertEqual(ConfigManager(case.path).load()["nickname"], "Steve")


@unittest.skipUnless(os.name == "nt", "Проверка реальных окон на Windows")
class WindowsReview(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch("requests.sessions.Session.request", side_effect=AssertionError("HTTP disabled")))
        self.case = test_window.WindowTests()
        self.addCleanup(self.case.doCleanups)
        self.case.setUp()
        self.app = self.case.app

    def tearDown(self):
        self.case.tearDown()

    def test_back_preserves_selected_loader(self):
        """Возврат из предпросмотра восстанавливает точную версию загрузчика."""
        self.app.pack_button.invoke()
        self.case.process_events(.3)
        dialog = self.app.pack_window
        dialog.modes["other"].invoke()
        dialog._choose_version("1.2-beta")
        dialog.name.insert(0, "Draft")
        path = self.case.root / "preview.mrpack"
        with ZipFile(path, "w") as archive:
            archive.writestr("modrinth.index.json", json.dumps({
                "game": "minecraft", "name": "Demo", "formatVersion": 1,
                "dependencies": {"minecraft": "1.21.1"}, "files": []
            }))
        dialog._preview_archive(read_mrpack(path))
        dialog._back()
        self.case.process_events(.3)
        self.assertEqual((dialog.name.get(), dialog.mode, dialog.version), ("Draft", "other", "1.2-beta"))

    def test_short_screen_reaches_save(self):
        """Кнопка сохранения должна помещаться при 1280×720 и 150%."""
        ctk.set_window_scaling(1.5)
        ctk.set_widget_scaling(1.5)
        self.case.process_events(.3)
        with patch.object(LauncherDialog, "winfo_screenheight", return_value=720), \
                patch.object(LauncherDialog, "winfo_screenwidth", return_value=1280):
            dialog = self.case.open_settings()
            button = dialog.save_button
            self.assertTrue(button.winfo_ismapped())
            top = button.winfo_rooty()
            self.assertGreaterEqual(top, 0)
            bottom = top + button.winfo_height()
            self.assertLessEqual(bottom, 720, f"Кнопка занимает y={top}…{bottom}")

    def test_tab_enters_main_window(self):
        """С главного окна Tab должен хотя бы куда-то переводить фокус."""
        a = self.app
        self.assertNotEqual(str(a.tk.call("tk_focusNext", a._w)), str(a._w))

    def test_refresh_coalesces_local_scans(self):
        """Восемь запросов во время одного долгого прохода не запускают восемь проходов."""
        started, release = threading.Event(), threading.Event()
        counter = 0
        mutex = threading.Lock()

        def scan():
            nonlocal counter
            with mutex:
                counter += 1
            started.set()
            release.wait(5)
            return []

        self.case.backend.local_versions.side_effect = scan
        self.case.backend.versions.reset_mock()
        try:
            self.app._load_versions_async()
            self.assertTrue(started.wait(2))
            for _ in range(7):
                self.app._load_versions_async()
                self.case.process_events(.03)
            with mutex:
                self.assertEqual(counter, 1)
            self.assertTrue(self.case.backend.versions.called, "Remote catalog waited for slow disk scan")
        finally:
            release.set()
            self.case.process_events(.25)
        self.assertEqual(counter, 2)
        self.assertFalse(self.app.catalog.reading)


if __name__ == "__main__":
    unittest.main()
