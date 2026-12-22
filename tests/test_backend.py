"""Use small synthetic Minecraft and Java distributions. No real HTTP or game files."""
import hashlib
import json
import os
import unittest
from io import BytesIO
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch
from zipfile import ZipFile

import requests

from launcher.core import minecraft_backend
from launcher.core.java_manager import JavaManager
from launcher.core.minecraft_backend import MinecraftBackend
from launcher.downloads import downloads, runtime_download


def spec(url, content):
    return {"url": url, "sha1": hashlib.sha1(content).hexdigest(), "size": len(content)}


def response(content, status=200):
    result = requests.Response()
    result.status_code = status
    result.raw = BytesIO(content)
    return result


class BackendTests(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.backend = MinecraftBackend(self.root)
        self.enterContext(patch.object(downloads.time, "sleep"))
        self.enterContext(patch.object(runtime_download, "_platform_catalog", None))
        self.get = self.enterContext(patch("requests.Session.get", side_effect=self.reply))
        self.http = {}
        self.callbacks = {"setStatus": Mock(), "setMax": Mock(), "setProgress": Mock()}
        self.jar = self.root / "versions" / "test" / "test.jar"
        self.manifest = self.jar.with_suffix(".json")
        self.asset = b"sound"
        digest = hashlib.sha1(self.asset).hexdigest()
        key = f"{digest[:2]}/{digest}"
        self.object_path = self.root / "assets" / "objects" / key
        self.http[f"https://resources.download.minecraft.net/{key}"] = self.asset
        index = {"objects": {"sample": {"hash": digest, "size": len(self.asset)}}}
        self.data = {
            "id": "test", "type": "release", "mainClass": "Game",
            "arguments": {"game": ["--gameDir", "${game_directory}", "--xuid", "${auth_xuid}",
                                   "--clientId", "${clientid}", "--uuid", "${auth_uuid}"]},
            "downloads": {"client": self.register("jar", b"client")},
            "libraries": [{"name": "org.ftx:core:1", "downloads": {"artifact": self.register("lib", b"core")}}],
            "assets": "test", "assetIndex": self.register("index", index),
        }
        self.publish()

    def register(self, url, data):
        content = json.dumps(data).encode() if isinstance(data, dict) else data
        self.http[url] = content
        return spec(url, content)

    def publish(self):
        entry = {"id": "test", "type": "release", **self.register("version", self.data)}
        self.register(minecraft_backend._CATALOG, {"versions": [entry]})

    def reply(self, url, **kwargs):
        self.assertEqual(kwargs["timeout"], (5, 10))
        return response(self.http[url])

    def install(self):
        self.backend.install("test", self.callbacks)

    def test_local_catalog_ignores_defects_of_neighbors(self):
        self.assertEqual(self.backend.local_versions(), [])
        self.assertEqual(list(self.root.iterdir()), [])
        self.install()
        self.get.reset_mock()
        for name, content in (("invalid", b"{"), ("bad-encoding", b"\xff"), ("only-json", b'{"id":"only-json"}')):
            folder = self.root / "versions" / name
            folder.mkdir()
            (folder / f"{name}.json").write_bytes(content)
        found = {item["id"]: item["installed"] for item in self.backend.local_versions()}
        self.assertEqual(found, {"test": True, "invalid": False, "bad-encoding": False, "only-json": False})
        self.install()
        self.get.assert_not_called()

    def test_only_incomplete_files_are_replaced(self):
        self.manifest.parent.mkdir(parents=True)
        self.manifest.write_bytes(self.http["version"])
        self.assertFalse(self.backend.installed("test"))
        self.install()
        self.assertTrue(self.backend.installed("test"))
        self.assertEqual(self.callbacks["setMax"].call_args_list[-1].args, (1,))
        self.assertEqual(self.callbacks["setProgress"].call_args_list[-1].args, (1,))
        self.get.reset_mock()
        self.object_path.write_bytes(b"wrong")
        self.assertFalse(self.backend.installed("test"))
        self.install()
        self.assertEqual(self.object_path.read_bytes(), self.asset)
        self.assertEqual(self.get.call_count, 2)  # Catalog and the single damaged object.
        self.jar.unlink()
        self.assertFalse(self.backend.installed("test"))
        self.install()
        self.assertEqual(self.jar.read_bytes(), b"client")
        library = self.root / "libraries" / "org" / "ftx" / "core" / "1" / "core-1.jar"
        library.unlink()
        self.assertFalse(self.backend.installed("test"))
        self.install()
        self.assertTrue(self.backend.installed("test"))

    def test_malformed_platform_rules_do_not_hide_good_versions(self):
        self.install()
        self.get.reset_mock()
        for name, rule in (
            ("unknown", {"action": "bad"}),
            ("bad-regex", {"action": "allow", "os": {"version": "["}}),
        ):
            folder = self.root / "versions" / name
            folder.mkdir()
            data = {**self.data, "id": name, "libraries": [{"name": "org.ftx:core:1", "rules": [rule]}]}
            (folder / f"{name}.json").write_text(json.dumps(data))
        found = {item["id"]: item["installed"] for item in self.backend.local_versions()}
        self.assertEqual(found, {"test": True, "unknown": False, "bad-regex": False})
        self.get.assert_not_called()

    def test_broken_manifest_replaced_only_with_verified_download(self):
        self.manifest.parent.mkdir(parents=True)
        self.manifest.write_bytes(b"{")
        self.http["version"] = b"invalid"
        with self.assertRaises(requests.RequestException):
            self.install()
        self.assertEqual(self.manifest.read_bytes(), b"{")
        self.publish()
        self.install()
        self.assertTrue(self.backend.installed("test"))

    def test_invalid_conditional_jvm_and_legacy_arguments_require_repair(self):
        self.install()
        for change in (
            {"arguments": {"game": [None]}},
            {"arguments": {"game": [{"value": ["--flag", None]}]}},
            {"arguments": {"game": [], "jvm": [{"value": "-X", "rules": [{"action": "wrong"}]}]}},
            {"arguments": {"game": [], "jvm": [{"value": "-X", "compatibilityRules": [None]}]}},
            {"arguments": {"game": [], "jvm": [{"value": "-X", "rules": [{"action": "allow", "os": {"version": "["}}]}]}},
            {"minecraftArguments": ["--arg"]},
        ):
            with self.subTest(change=change):
                self.manifest.write_text(json.dumps({**self.data, **change}), encoding="utf-8")
                self.assertFalse(self.backend.installed("test"))
                self.install()
                self.assertTrue(self.backend.installed("test"))
        self.data["arguments"]["game"].append({"rules": [{"action": "allow"}], "value": ["--foo", "bar"]})
        self.manifest.write_text(json.dumps(self.data), encoding="utf-8")
        self.assertTrue(self.backend.installed("test"))
        self.assertIn("--foo", self.backend.command("test", "Player", 1024, "java"))

    def test_scan_publishes_immutable_snapshots_and_reuses_shared_assets_only_within_pass(self):
        self.install()
        other = self.jar.parent.parent / "later"
        other.mkdir()
        (other / "later.json").write_text(json.dumps({
            **self.data, "id": "later", "releaseTime": "2026-01-01", "jar": "test",
        }), encoding="utf-8")
        published = []
        with patch.object(minecraft_backend, "matches", wraps=downloads.matches) as verify:
            final = self.backend.scan_versions("test", published.append)
            self.assertEqual(len(published), 2)
            self.assertTrue(all(v["checking"] for v in published[0]))
            self.assertTrue(published[1][0]["checking"])
            self.assertTrue(published[1][1]["installed"])
            self.assertTrue(all(v["installed"] and "checking" not in v for v in final))
            self.assertEqual(verify.call_count, 4)  # Client, library, index and asset, exactly once.
        self.object_path.unlink()
        self.assertTrue(all(v["broken"] for v in self.backend.local_versions()))
        with self.assertRaises(InterruptedError):
            self.backend.scan_versions("test", published.append, Mock(side_effect=InterruptedError))

    def test_native_only_library_never_requests_a_plain_jar(self):
        content = BytesIO()
        with ZipFile(content, "w") as archive:
            archive.writestr("test.dll", b"binary")
        library = self.data["libraries"][0]
        library["natives"] = dict.fromkeys(("windows", "linux", "osx"), "native")
        library["downloads"] = {"classifiers": {
            "native": {**self.register("native", content.getvalue()), "path": "native.jar"}
        }}
        self.publish()
        self.install()
        self.assertTrue(self.backend.installed("test"))
        self.assertEqual((self.jar.parent / "natives/test.dll").read_bytes(), b"binary")

    def test_native_extraction_and_repair(self):
        content = BytesIO()
        with ZipFile(content, "w") as archive:
            archive.writestr("test.dll", b"binary")
        library = self.data["libraries"][0]
        library["natives"] = {"windows": "native", "linux": "native", "osx": "native"}
        library["downloads"]["classifiers"] = {
            "native": {**self.register("native", content.getvalue()), "path": "native.jar"}
        }
        self.publish()
        self.install()
        binary = self.jar.parent / "natives" / "test.dll"
        self.assertEqual(binary.read_bytes(), b"binary")
        binary.write_bytes(b"broken")
        self.assertFalse(self.backend.installed("test"))
        self.install()
        self.assertEqual(binary.read_bytes(), b"binary")

    def test_launch_arguments_use_profile_and_skip_unresolved_xbox_flags(self):
        self.install()
        profile = self.root / "profiles" / "test"
        command = self.backend.command("test", "Player", 2048, "java", game_dir=profile)
        self.assertEqual(command[0], "java")
        self.assertEqual(command[command.index("--gameDir") + 1], str(profile))
        self.assertIn("-Xmx2048M", command)
        self.assertNotIn("--xuid", command)
        self.assertNotIn("--clientId", command)
        self.assertNotIn("${", " ".join(command))
        self.assertFalse(profile.exists())
        self.assertEqual(self.backend.offline_uuid("Player"), "a01e3843-e521-3998-958a-f459800e4d11")

    def test_version_filter_and_timeout_retry(self):
        content = json.dumps({"versions": [
            {"id": "snapshot", "type": "snapshot"}, {"id": "stable", "type": "release"},
        ]}).encode()
        self.get.side_effect = [requests.Timeout(), response(content), response(content)]
        self.assertEqual([item["id"] for item in self.backend.versions(False)], ["stable"])
        self.assertEqual(len(self.backend.versions(True)), 2)
        self.assertEqual(self.get.call_count, 3)

    def test_cancel_during_transfer_leaves_original_file_intact(self):
        self.jar.parent.mkdir(parents=True)
        self.jar.write_bytes(b"old")

        def check():
            if self.get.called:
                raise InterruptedError

        with self.assertRaises(InterruptedError):
            downloads.download_files({self.jar: self.data["downloads"]["client"]}, "test", {"checkCancelled": check})
        self.assertEqual(self.jar.read_bytes(), b"old")
        self.assertEqual(list(self.jar.parent.iterdir()), [self.jar])

    def test_cancel_during_local_validation_is_not_a_corrupt_install(self):
        self.install()
        with self.assertRaises(InterruptedError):
            self.backend.installed("test", Mock(side_effect=[None, InterruptedError()]))

    def test_permanent_http_failure_does_not_publish_partial_file(self):
        self.get.side_effect = [response(b"missing", 404)]
        with self.assertRaises(requests.HTTPError):
            downloads.download_files({self.jar: self.data["downloads"]["client"]}, "test", {})
        self.assertFalse(self.jar.exists())
        self.get.assert_called_once()

    def publish_runtime(self):
        name = "bin/java.exe" if os.name == "nt" else "bin/java"
        manifest = {"files": {
            name: {"type": "file", "executable": True, "downloads": {"raw": self.register("java", b"binary")}},
            "empty": {"type": "file", "downloads": {"raw": self.register("empty", b"")}},
        }}
        release = {"manifest": self.register("runtime", manifest), "version": {"name": "21", "released": "2026-01-01"}}
        platform = runtime_download._get_jvm_platform_string()
        self.register(runtime_download._JVM_MANIFEST_URL, {platform: {"runtime-test": [release]}})

    def test_java_install_uses_same_transport_and_verifies_cached_files(self):
        self.publish_runtime()
        self.data["javaVersion"] = {"component": "runtime-test", "majorVersion": 21}
        self.publish()
        self.install()
        self.assertFalse((self.root / "runtime").exists())
        manager = JavaManager(self.root)
        manager_scan = self.enterContext(patch.object(manager, "scan", return_value=[]))
        probe = self.enterContext(patch.object(manager, "probe", side_effect=lambda path: {
            "path": str(path), "major": 21, "version": "Java 21",
        }))
        chosen = manager.ensure_for_version("test", "", self.callbacks)
        self.assertEqual(manager_scan.call_count, 1)
        self.assertEqual(probe.call_count, 1)
        self.assertEqual(runtime_download.get_jvm_runtime_information("runtime-test")["name"], "21")
        self.assertTrue(runtime_download.bundled_ready("runtime-test", self.root))
        binary = Path(runtime_download.get_executable_path("runtime-test", self.root))
        self.assertEqual(Path(chosen["path"]), binary)
        binary.write_bytes(b"broken")
        self.assertFalse(runtime_download.bundled_ready("runtime-test", self.root))
        self.assertEqual(manager.ensure_for_version("test", "", self.callbacks), chosen)
        self.assertEqual(binary.read_bytes(), b"binary")
        self.assertTrue(runtime_download.bundled_ready("runtime-test", self.root))
        with self.assertRaises(InterruptedError):
            runtime_download.bundled_ready("runtime-test", self.root, Mock(side_effect=InterruptedError))

    def test_manual_java_on_clean_install_does_not_download_runtime(self):
        self.data["javaVersion"] = {"component": "runtime-test", "majorVersion": 21}
        self.publish()
        self.install()
        manager = JavaManager(self.root)
        manual = {"path": "manual", "major": 21, "version": "Java 21"}
        with patch.object(manager, "probe", return_value=manual) as probe:
            self.assertEqual(manager.ensure_for_version("test", "manual", self.callbacks), manual)
            probe.assert_called_once_with("manual")
        self.assertFalse((self.root / "runtime").exists())

    def test_interrupted_java_with_executable_stays_incomplete_until_repaired(self):
        self.publish_runtime()
        self.assertTrue(runtime_download.bundled_ready("runtime-test", self.root))  # Unmanaged runtime.

        def check():
            if self.callbacks["setProgress"].call_count == 2:
                raise InterruptedError

        with self.assertRaises(InterruptedError):
            runtime_download.install_jvm_runtime("runtime-test", self.root, {**self.callbacks, "checkCancelled": check})
        self.assertIsNotNone(runtime_download.get_executable_path("runtime-test", self.root))
        self.assertFalse(runtime_download.bundled_ready("runtime-test", self.root))
        self.get.reset_mock()
        runtime_download.install_jvm_runtime("runtime-test", self.root, self.callbacks)
        self.assertTrue(runtime_download.bundled_ready("runtime-test", self.root))
        self.assertEqual(self.get.call_count, 1)  # Only the manifest was needed for recovery.

    def test_cancel_when_java_catalog_times_out_skips_retries(self):
        self.get.side_effect = requests.Timeout()

        def check():
            if self.get.called:
                raise InterruptedError

        with self.assertRaises(InterruptedError):
            runtime_download.get_jvm_runtimes(check)
        self.get.assert_called_once()
