"""All user data, archive contents, HTTP replies and loader profiles here are synthetic."""
from __future__ import annotations

import hashlib
import json
import unittest
from dataclasses import replace
from io import BytesIO
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch
from zipfile import ZipFile

import requests
from PIL import Image

from launcher.core.launch_tasks import Cancelled, Progress
from launcher.core.modpacks import Pack, PackStore, read_mrpack
from launcher.downloads import forge_install, loaders
from launcher.ui import pack_icon
from tests.test_backend import response


def mod(path="mods/core.jar", env="required"):
    return {
        "path": path, "fileSize": 3, "env": {"client": env},
        "downloads": ["https://cdn.modrinth.com/a", "https://cdn.modrinth.com/b"],
        "hashes": {"sha1": hashlib.sha1(b"mod").hexdigest(), "sha512": hashlib.sha512(b"mod").hexdigest()},
    }


class PackTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))
        self.store = PackStore(self.root / "modpacks")
        self.source = self.root / "client.mrpack"
        self.data = {"formatVersion": 1, "game": "minecraft", "name": "Сборка",
                     "dependencies": {"minecraft": "1.21.4", "fabric-loader": "0.20.1"}, "files": []}
        self.get = self.enterContext(patch("requests.Session.get", side_effect=AssertionError("unexpected HTTP")))
        self.enterContext(patch("launcher.downloads.downloads.time.sleep"))
        self.icon = pack_icon.png_bytes(pack_icon.cube())

    def prepare(self, overrides=None):
        with ZipFile(self.source, "w") as archive:
            archive.writestr("modrinth.index.json", json.dumps(self.data))
            for path, content in (overrides or {}).items():
                archive.writestr(path, content)
        return read_mrpack(self.source)

    def test_readable_folder_names_keep_separate_ids(self):
        ids = {}
        for name in ("Мой мир", "Nether:Sky", "Nether/Sky", "CON", ".runtime", " .. "):
            ids[name] = self.store.create(Pack(name, "1.21"), self.icon, Progress())
        entries = PackStore(self.store.root).entries()
        self.assertEqual({item["pack"].name: item["id"] for item in entries}, ids)
        actual = {item["pack"].name: item["folder"].parent for item in entries}
        for path in actual.values():
            self.assertEqual(path.resolve().parent, self.store.root)
            self.assertNotEqual(path, self.store.runtime)
        self.assertEqual(actual["Мой мир"].name, "Мой мир")
        self.assertEqual(actual["Nether:Sky"].name, "Nether_Sky")
        self.assertEqual(actual["Nether/Sky"].name, "Nether_Sky (2)")
        self.assertEqual(actual["CON"].name, "_CON")

    def legacy_folder(self):
        folder = self.store.root / "983cb3dfa86949469f08da6e7ad7c337"
        (folder / "game/saves/World").mkdir(parents=True)
        (folder / "game/saves/World/level.dat").write_bytes(b"world")
        (folder / "game/options.txt").write_bytes(b"options")
        (folder / "icon.png").write_bytes(self.icon)
        (folder / "pack.json").write_text(json.dumps({"name": "Мир", "game": "1.21",
                                                       "loader": "fabric", "version": "0.20.1"}))
        return folder

    def test_legacy_rename_keeps_worlds_icon_and_last_selection(self):
        old = self.legacy_folder()
        other = self.store.root / "Мир"
        other.mkdir()
        (other / "file.txt").write_bytes(b"existing")
        uid = "pack:" + old.name
        self.assertEqual(self.store.entries()[0]["id"], uid)
        self.assertEqual(self.store.rename_legacy_folders(), 0)
        self.assertFalse(old.exists())
        self.assertEqual(self.store.rename_legacy_folders(), 0)
        item, = PackStore(self.store.root).entries()
        self.assertEqual(item["id"], uid)
        self.assertEqual(item["folder"], self.store.root / "Мир (2)/game")
        self.assertEqual((item["folder"] / "saves/World/level.dat").read_bytes(), b"world")
        self.assertEqual((item["folder"] / "options.txt").read_bytes(), b"options")
        self.assertEqual(item["icon"].read_bytes(), self.icon)
        self.assertEqual((other / "file.txt").read_bytes(), b"existing")

    def test_locked_legacy_folder_is_readable_and_retried(self):
        old = self.legacy_folder()
        uid = "pack:" + old.name
        with patch.object(Path, "rename", side_effect=PermissionError):
            self.assertEqual(self.store.rename_legacy_folders(), 1)
        entry, = self.store.entries()
        self.assertEqual((entry["id"], entry["folder"]), (uid, old / "game"))
        self.assertEqual(self.store.rename_legacy_folders(), 0)
        entry, = self.store.entries()
        self.assertEqual((entry["id"], entry["folder"]), (uid, self.store.root / "Мир/game"))

    def test_client_files_mirrors_overrides_and_private_worlds(self):
        self.data["files"] = [mod(), mod("mods/optional.jar", "optional"),
                              mod("mods/server.jar", "unsupported"), mod("config/client.txt")]
        archive = self.prepare({"client-overrides/config/client.txt": "client",
                                "overrides/config/client.txt": "base", "overrides/options.txt": "settings",
                                "server-overrides/ops.json": "server"})
        self.assertEqual(archive.pack, Pack("Сборка", "1.21.4", "fabric", "0.20.1"))
        self.get.side_effect = [response(b"", 404), response(b"mod")]
        name = replace(archive.pack, name="Свой мир")
        uid = self.store.create(name, self.icon, Progress(), archive=archive, optional=False)
        self.assertEqual([call.args[0] for call in self.get.call_args_list], mod()["downloads"])
        entry, = PackStore(self.store.root).entries()
        self.assertEqual((entry["id"], entry["pack"]), (uid, name))
        self.assertEqual(entry["folder"].parent.name, name.name)
        self.assertEqual(entry["icon"].read_bytes(), self.icon)
        game = entry["folder"]
        self.assertEqual((game / "config/client.txt").read_bytes(), b"client")
        self.assertEqual((game / "options.txt").read_bytes(), b"settings")
        self.assertEqual((game / "mods/core.jar").read_bytes(), b"mod")
        self.assertFalse((game / "mods/optional.jar").exists())
        self.assertFalse((game / "mods/server.jar").exists())
        self.assertFalse((game / "ops.json").exists())
        self.assertFalse(self.store.runtime.exists())

    def test_optional_files_and_sha512(self):
        item = mod(env="optional")
        del item["hashes"]["sha1"]
        self.data["files"] = [item]
        archive = self.prepare()
        self.get.side_effect = [response(b"mod")]
        self.store.create(archive.pack, self.icon, Progress(), archive=archive)
        self.assertEqual((self.store.entries()[0]["folder"] / "mods/core.jar").read_bytes(), b"mod")

    def test_bad_hash_rollback(self):
        item = mod()
        item["hashes"]["sha512"] = "0" * 128
        self.data["files"] = [item]
        archive = self.prepare()
        self.get.side_effect = [response(b"mod") for _ in range(3)]
        with self.assertRaises(requests.RequestException):
            self.store.create(archive.pack, self.icon, Progress(), archive=archive)
        self.assertEqual(list(self.store.root.iterdir()), [])

    def test_cancel_and_changed_index_leave_nothing_behind(self):
        self.data["files"] = [mod()]
        archive = self.prepare()
        task = Progress()

        def cancel(*args, **kwargs):
            task.cancel()
            return response(b"mod")

        self.get.side_effect = cancel
        with self.assertRaises(Cancelled):
            self.store.create(archive.pack, self.icon, task, archive=archive)
        self.data["name"] = "Other"
        self.prepare()
        with self.assertRaisesRegex(ValueError, "изменился"):
            self.store.create(archive.pack, self.icon, Progress(), archive=archive)
        self.assertEqual(list(self.store.root.iterdir()), [])

    def test_reject_bad_paths_in_both_types_of_file(self):
        for path in ("../escape", "a/../../oops", r"C:\data", "/absolute", "a/.. /b", "aux.txt",
                     r"mods\..\..\ops", "mods/m.jar:zone"):
            with self.subTest(path=path):
                self.data["files"] = [mod(path)]
                with self.assertRaises(ValueError):
                    self.prepare()
                self.data["files"] = []
                with self.assertRaises(ValueError):
                    self.prepare({"client-overrides/" + path: "no"})
        self.get.assert_not_called()

    def test_reject_invalid_metadata(self):
        self.source.write_bytes(b"not an archive")
        with self.assertRaises(ValueError):
            read_mrpack(self.source)
        for key, value in (("formatVersion", 2), ("game", "other"), ("dependencies", {"minecraft": "../bad"}),
                           ("dependencies", {"minecraft": "1", "forge": "a", "quilt-loader": "b"}),
                           ("files", [{**mod(), "downloads": ["http://localhost/"]}]),
                           ("files", [{**mod(), "hashes": {}}]), ("files", [mod(), mod()])):
            with self.subTest(key=key, value=value), patch.dict(self.data, {key: value}), self.assertRaises(ValueError):
                self.prepare()

    def test_local_mod_is_copied_and_duplicate_names_do_not_replace_packs(self):
        local = self.root / "mod.jar"
        local.write_bytes(b"local")
        pack = Pack("Моды", "1.21.1", "forge", "52.0.1")
        self.store.create(pack, self.icon, Progress(), mods=(local,))
        with self.assertRaises(ValueError):
            self.store.create(replace(pack, name="моды"), self.icon, Progress())
        with self.assertRaises(ValueError):
            self.store.create(replace(pack, name="Another"), self.icon, Progress(), mods=(local, local))
        entry, = self.store.entries()
        self.assertEqual((entry["folder"] / "mods/mod.jar").read_bytes(), local.read_bytes())
        self.assertEqual(local.read_bytes(), b"local")
        self.assertEqual(Pack("Vanilla 1.21", "1.21").label, "Vanilla 1.21")

    def test_icon_crop_and_decoration_preserve_original_file(self):
        path = self.root / "cover.jpg"
        Image.new("RGB", (240, 400), "blue").save(path)
        raw = path.read_bytes()
        icon = pack_icon.read_icon(path)
        decorated = pack_icon.decorate(icon, 0)
        with Image.open(BytesIO(pack_icon.png_bytes(decorated))) as loaded:
            self.assertEqual(loaded.size, (256, 256))
            self.assertNotEqual(loaded.tobytes(), icon.tobytes())
        self.assertEqual(path.read_bytes(), raw)


class LoaderTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))
        self.enterContext(patch("requests.sessions.Session.request", side_effect=AssertionError("unexpected HTTP")))
        loaders._metadata.cache_clear()
        self.addCleanup(loaders._metadata.cache_clear)

    def test_stable_latest_and_version_filtering(self):
        meta = [{"loader": {"version": "0.20.0-beta", "stable": False}},
                {"loader": {"version": "0.9.0", "stable": True}},
                {"loader": {"version": "0.19.0", "stable": True}}]
        with patch.object(loaders.requests, "get", return_value=response(json.dumps(meta).encode())):
            versions, stable = loaders.loader_versions("fabric", "1.21.1")
            self.assertEqual((versions[0], stable), ("0.20.0-beta", "0.19.0"))
        neo = {"versions": ["21.1.9", "21.1.134", "21.10.10", "26.4.1.0-beta", "21.0.2"]}
        with patch.object(loaders.requests, "get", return_value=response(json.dumps(neo).encode())) as get:
            self.assertEqual(loaders.loader_versions("neoforge", "1.21.1"), (["21.1.134", "21.1.9"], "21.1.134"))
            self.assertEqual(loaders.loader_versions("neoforge", "26.4.1"), (["26.4.1.0-beta"], ""))
            self.assertEqual(loaders.loader_versions("neoforge", "1.21"), (["21.0.2"], "21.0.2"))
            get.assert_called_once_with(loaders._NEO, timeout=(4, 10))
        xml = ("<metadata><versioning><versions><version>1.20.1-47.4.4</version>"
               "<version>1.20.1-47.4.7</version></versions></versioning></metadata>")
        with patch.object(loaders.requests, "get", side_effect=[
            response(xml.encode()), response(b'{"promos":{"1.20.1-recommended":"47.4.4"}}'),
        ]):
            self.assertEqual(loaders.loader_versions("forge", "1.20.1"), (["47.4.7", "47.4.4"], "47.4.4"))

    def test_invalid_metadata_then_retry_and_successful_cache(self):
        with patch.object(loaders.requests, "get", side_effect=[
            response(b"{"), response(b'[{"loader":{}}]'), response(b'[{"loader":{"version":"1.0"}}]'),
        ]) as get:
            for _ in range(2):
                with self.assertRaises(ValueError):
                    loaders.loader_versions("fabric", "1.21")
            for _ in range(2):
                self.assertEqual(loaders.loader_versions("fabric", "1.21"), (["1.0"], "1.0"))
            self.assertEqual(get.call_count, 3)
        with patch.object(loaders.requests, "get", side_effect=[
            response(b"<html/>"), response(b"<metadata><versioning><versions/></versioning></metadata>"),
            response(b'{"promos":{}}'),
        ]):
            with self.assertRaises(ValueError):
                loaders.loader_versions("forge", "1.20.1")
            self.assertEqual(loaders.loader_versions("forge", "1.20.1"), ([], ""))

    def test_local_pack_runtime_requires_game_java_and_intact_loader_without_network(self):
        pack = Pack("FTX", "1.21.4", "fabric", "0.20.1")
        runtime = loaders.PackRuntime(self.root, "manual")
        java = self.enterContext(patch.object(loaders.JavaManager, "best_for_version", return_value=None))
        self.assertFalse(runtime.ready(pack))
        java.assert_not_called()
        game = self.root / "versions" / pack.game
        game.mkdir(parents=True)
        jar = game / "1.21.4.jar"
        jar.write_bytes(b"client")
        (game / "1.21.4.json").write_text(json.dumps({
            "id": pack.game, "type": "release", "mainClass": "Main", "libraries": [],
            "arguments": {"game": []}, "downloads": {"client": {"size": 6}},
        }))
        runtime = loaders.PackRuntime(self.root, "manual")
        self.assertFalse(runtime.ready(Pack("vanilla", pack.game)))
        self.assertEqual(java.call_args.args, (pack.game, "manual"))
        java.side_effect = ValueError("invalid manual Java")
        with self.assertRaisesRegex(ValueError, "invalid manual Java"):
            loaders.PackRuntime(self.root, "bad").ready(pack)
        java.side_effect = None
        java.return_value = {"path": "manual"}
        runtime = loaders.PackRuntime(self.root, "manual")
        self.assertTrue(runtime.ready(Pack("vanilla", pack.game)))
        self.assertFalse(runtime.ready(pack))
        target = "fabric-loader-0.20.1-1.21.4"
        profile = self.root / "versions" / target / f"{target}.json"
        profile.parent.mkdir()
        profile.write_text(json.dumps({
            "id": target, "inheritsFrom": pack.game, "jar": pack.game, "mainClass": "FabricClient",
            "libraries": [{"name": "example:lib:1", "sha1": hashlib.sha1(b"lib").hexdigest()}],
        }))
        self.assertFalse(runtime.ready(pack))
        self.assertFalse((self.root / "libraries").exists())
        library = self.root / "libraries/example/lib/1/lib-1.jar"
        library.parent.mkdir(parents=True)
        library.write_bytes(b"lib")
        self.assertTrue(runtime.ready(pack))
        self.assertEqual(runtime.local(pack), (runtime.backend, target, "manual"))
        library.write_bytes(b"bad")
        self.assertIsNone(runtime.local(pack))
        library.write_bytes(b"lib")
        jar.unlink()
        self.assertIsNone(runtime.local(pack))

    def test_pinned_profile_repair_offline_reuse_and_command(self):
        pack = Pack("FTX", "1.21.4", "fabric", "0.20.1")
        game = self.root / "versions" / pack.game
        game.mkdir(parents=True)
        (game / "1.21.4.json").write_text(json.dumps({
            "id": pack.game, "type": "release", "libraries": [], "assets": "example",
            "arguments": {"jvm": ["-cp", "${classpath}", "-Dnative=${natives_directory}"],
                          "game": ["--gameDir", "${game_directory}"]},
        }))
        target = "fabric-loader-0.20.1-1.21.4"
        manifest = self.root / "versions" / target / (target + ".json")
        manifest.parent.mkdir()
        manifest.write_bytes(b"{")
        profile = {"inheritsFrom": pack.game, "mainClass": "FabricClient",
                   "libraries": [{"name": "example:lib:1", "url": "https://example.invalid"}]}
        get = self.enterContext(patch("requests.Session.get",
                                      side_effect=[response(json.dumps(profile).encode()), response(b"lib")]))
        self.enterContext(patch.object(loaders.MinecraftBackend, "install"))
        java = self.enterContext(patch.object(loaders.JavaManager, "ensure_for_version", return_value={"path": "java"}))
        for _ in range(2):
            backend, version, executable = loaders.prepare_pack(pack, self.root, "", Progress())
            self.assertEqual(version, target)
            self.assertEqual(java.call_args.args[0], pack.game)
            cmd = backend.command(version, "Dummy", 1024, executable, None, self.root / "own", native_version=pack.game)
            self.assertIn("FabricClient", cmd)
            self.assertIn(str(game / "1.21.4.jar"), cmd[cmd.index("-cp") + 1])
            self.assertIn("-Dnative=" + str(game / "natives"), cmd)
            self.assertEqual(cmd[cmd.index("--gameDir") + 1], str(self.root / "own"))
        self.assertEqual(get.call_count, 2)

    def test_neoforge_profile_uses_parent_jar(self):
        version = "neoforge-21.1.9"
        path = self.root / "versions" / version / (version + ".json")
        path.parent.mkdir(parents=True)
        path.write_text('{"inheritsFrom":"1.21.1","mainClass":"test"}')
        with patch.object(forge_install.Neoforge, "install") as install:
            forge_install.install("neoforge", "1.21.1", "21.1.9", str(self.root), "dummy")
            install.assert_called_once_with("1.21.1", str(self.root), {}, "dummy", "21.1.9")
        self.assertEqual(json.loads(path.read_bytes())["jar"], "1.21.1")

    def test_forge_uses_pinned_version_and_skips_completed_installer(self):
        pack = Pack("Forge", "1.20.1", "forge", "47.4.7")
        target = "1.20.1-forge-47.4.7"
        path = self.root / "versions" / target / (target + ".json")
        path.parent.mkdir(parents=True)
        path.write_text('{"id":"1.20.1-forge-47.4.7","mainClass":"Main","inheritsFrom":"1.20.1"}')
        with patch.object(forge_install, "get_mod_loader") as factory:
            factory.return_value.get_installed_version.return_value = target
            forge_install.install("forge", pack.game, pack.version, str(self.root), "dummy")
            factory.return_value.install.assert_called_once_with(
                "1.20.1", str(self.root), loader_version="47.4.7", java="dummy"
            )
        with patch.object(loaders.subprocess, "Popen") as spawn:
            child = spawn.return_value.__enter__.return_value
            child.poll.return_value = child.returncode = 0
            for _ in range(2):
                loaders._install_forge(pack, self.root, "dummy", path, Progress())
            self.assertEqual(spawn.call_count, 1)
            self.assertEqual(spawn.call_args.args[0][-5:], ["forge", "1.20.1", "47.4.7", str(self.root), "dummy"])

    def test_forge_requires_library_before_publishing_marker_and_rechecks_on_next_launch(self):
        pack = Pack("Forge", "1.20.1", "forge", "47.4.7")
        target = "1.20.1-forge-47.4.7"
        path = self.root / "versions" / target / (target + ".json")
        path.parent.mkdir(parents=True)
        path.write_text(json.dumps({
            "id": target, "mainClass": "Main", "inheritsFrom": pack.game, "jar": pack.game,
            "libraries": [{"name": "example:core:1", "downloads": {"artifact": {
                "sha1": hashlib.sha1(b"valid").hexdigest(), "size": 5,
            }}}],
        }))
        marker = path.with_suffix(".installed")
        marker.touch()
        library = self.root / "libraries/example/core/1/core-1.jar"
        with patch.object(loaders.subprocess, "Popen") as spawn:
            child = spawn.return_value.__enter__.return_value
            child.poll.return_value = child.returncode = 0
            self.assertFalse(loaders._install_forge(pack, self.root, "java", path, Progress()))
            self.assertFalse(marker.exists())
            library.parent.mkdir(parents=True)
            library.write_bytes(b"valid")
            self.assertTrue(loaders._install_forge(pack, self.root, "java", path, Progress()))
            self.assertTrue(marker.is_file())
            self.assertTrue(loaders._install_forge(pack, self.root, "java", path, Progress()))
            self.assertEqual(spawn.call_count, 2)
            library.write_bytes(b"error")
            self.assertFalse(loaders._install_forge(pack, self.root, "java", path, Progress()))
            self.assertEqual(spawn.call_count, 3)
            self.assertFalse(marker.exists())

    def test_forge_timeout_stops_installer_and_never_marks_ready(self):
        pack = Pack("Forge", "1.20.1", "forge", "47.4.7")
        path = self.root / "forge.json"
        with patch.object(loaders.subprocess, "Popen") as spawn, \
                patch.object(loaders.subprocess, "run"), patch.object(loaders.os, "killpg", create=True), \
                patch.object(loaders.time, "monotonic", side_effect=[0, 901]):
            child = spawn.return_value.__enter__.return_value
            child.poll.return_value = None
            with self.assertRaises(RuntimeError):
                loaders._install_forge(pack, self.root, "java", path, Progress())
            child.kill.assert_called_once()
        self.assertFalse(path.with_suffix(".installed").exists())
