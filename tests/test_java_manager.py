"""Exercise Java selection with temporary files only, never a real Java executable."""
import json
import os
import subprocess
import unittest
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch

from launcher.core import java_manager
from launcher.core.java_manager import JavaManager


def java_version(value: str, code: int = 0) -> subprocess.CompletedProcess:
    return subprocess.CompletedProcess([], code, stdout="", stderr=f'openjdk version "{value}"')


class JavaManagerTest(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.manager = JavaManager(self.root)
        self.callbacks = {"setMax": Mock(), "setStatus": Mock()}
        self.run = self.enterContext(patch.object(java_manager.subprocess, "run", return_value=java_version("21.0.13")))
        self.runtime = self.enterContext(patch.object(java_manager, "runtime"))
        self.runtime.get_executable_path.return_value = None
        self.bins = self.enterContext(patch.object(self.manager, "_bin_dirs", return_value=[]))

    def binary(self, name: str = "java.exe") -> Path:
        path = self.root / "bin" / name
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(b"fake")
        return path

    def manifest(self, version: str, major: int) -> None:
        path = self.root / "versions" / version / f"{version}.json"
        path.parent.mkdir(parents=True)
        path.write_text(json.dumps({"javaVersion": {"majorVersion": major, "component": "test-jre"}}))

    def test_release_fallbacks(self):
        for version, major in [
            ("1.16.5", 8), ("1.18", 17), ("1.20.4", 17), ("1.20.5", 21),
            ("1.21.11", 21), ("26.1", 25),
        ]:
            with self.subTest(version=version):
                self.assertEqual(self.manager.required_major(version), major)

    def test_legacy_manual_selection_enforces_compatibility(self):
        path = self.binary()
        self.run.return_value = java_version("1.8.0_341")
        self.assertEqual(self.manager.validate_manual(path)["major"], 8)
        self.assertEqual(self.manager.validate_manual(path, "1.16.5")["major"], 8)
        with self.assertRaisesRegex(ValueError, "Java 8.*Java 21"):
            self.manager.ensure_for_version("1.21.11", str(path), self.callbacks)
        self.runtime.install_jvm_runtime.assert_not_called()
        self.bins.assert_not_called()

    def test_missing_manual_java_does_not_revert_to_automatic(self):
        with self.assertRaises(ValueError):
            self.manager.best_for_version("1.16.5", str(self.root / "missing" / "java.exe"))
        self.run.assert_not_called()
        self.bins.assert_not_called()

    def test_unrecognized_failed_or_timed_out_probes_rejected(self):
        path = self.binary()
        self.run.side_effect = [
            java_version("unknown"), java_version("21", 1), subprocess.TimeoutExpired("java", 5),
            OSError("access denied"),
        ]
        for _ in range(4):
            with self.assertRaises(ValueError):
                self.manager.validate_manual(path)
        self.assertEqual(self.run.call_count, 4)

    def test_manifest_beats_heuristic_and_cached_candidates(self):
        path = self.binary()
        self.manifest("snapshot-test", 21)
        self.assertIsNone(self.manager.best_for_version("snapshot-test"))
        self.runtime.get_executable_path.return_value = str(path)
        chosen = self.manager.ensure_for_version("snapshot-test", "", self.callbacks)
        self.assertEqual(chosen["path"], str(path))
        self.runtime.get_jvm_runtimes.assert_not_called()
        self.runtime.install_jvm_runtime.assert_not_called()
        self.assertEqual(self.bins.call_count, 1)

    def test_java_17_allowed_for_java_16_manifest(self):
        self.manifest("1.17.1", 16)
        self.run.return_value = java_version("17")
        self.assertEqual(self.manager.validate_manual(self.binary(), "1.17.1")["major"], 17)

    def test_parallel_scans_and_gui_pair_only_probe_once(self):
        binary = self.binary("java.exe" if os.name == "nt" else "java")
        if os.name == "nt":
            self.binary("javaw.exe")
        self.bins.return_value = [binary.parent, binary.parent]
        with ThreadPoolExecutor(max_workers=2) as executor:
            results = list(executor.map(lambda _: self.manager.scan(), range(2)))
        self.assertEqual([len(result) for result in results], [1, 1])
        self.assertEqual(self.run.call_count, 1)
        self.assertEqual(self.run.call_args.args[0], [str(binary), "-version"])
        binary.write_bytes(b"updated")
        self.run.return_value = java_version("25-ea")
        self.assertEqual(self.manager.scan()[0]["major"], 25)
        self.assertEqual(self.run.call_count, 2)
        binary.unlink()
        self.assertEqual(self.manager.scan(), [])

    def test_choose_latest_compatible_component_by_date(self):
        self.runtime.get_jvm_runtimes.return_value = ["new", "old", "other"]
        self.runtime.get_jvm_runtime_information.side_effect = [
            {"name": "21.0.7", "released": datetime(2025, 4, 1)},
            {"name": "21.0.5", "released": datetime(2024, 10, 1)},
            {"name": "25", "released": datetime(2025, 9, 1)},
        ]
        self.runtime.get_executable_path.return_value = str(self.binary())
        chosen = self.manager.ensure_for_version("1.21.11", "", self.callbacks)
        self.runtime.install_jvm_runtime.assert_called_once_with("new", self.root, callback=self.callbacks)
        self.assertEqual(chosen["major"], 21)

    def test_wrong_downloaded_java_rejected(self):
        self.manifest("1.16.5", 8)
        self.runtime.get_executable_path.side_effect = [None, str(self.binary())]
        with self.assertRaisesRegex(RuntimeError, "Java 8"):
            self.manager.ensure_for_version("1.16.5", "", self.callbacks)

    def test_cancellation_prevents_install(self):
        self.callbacks["checkCancelled"] = Mock(side_effect=InterruptedError)
        with self.assertRaises(InterruptedError):
            self.manager.ensure_for_version("1.21.11", "", self.callbacks)
        self.runtime.get_jvm_runtimes.assert_not_called()
        self.runtime.install_jvm_runtime.assert_not_called()
