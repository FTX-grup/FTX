"""Regression checks for the launcher entry point and project-relative paths."""
import runpy
import unittest
from contextlib import chdir
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from PIL import Image

from launcher.core.config_manager import ConfigManager
from launcher.paths import APP_DIR, MINECRAFT_DIR
from launcher.ui import app, launcher_theme

ROOT = Path(__file__).resolve().parents[1]


class LayoutTests(unittest.TestCase):
    def test_paths_are_independent_of_working_directory(self):
        with TemporaryDirectory() as other, chdir(other):
            self.assertEqual(APP_DIR, ROOT)
            self.assertEqual(ConfigManager().path, ROOT / "config" / "config.json")
            self.assertEqual(MINECRAFT_DIR, ROOT / "minecraft_data")
            self.assertEqual(app.MINECRAFT_DIR, MINECRAFT_DIR)
            for path in (launcher_theme.LOGO_ICON_PATH, launcher_theme.LOGO_PATH):
                self.assertEqual(path.parent, ROOT / "assets")
                with Image.open(path) as image:
                    image.verify()
            self.assertEqual(list(Path(other).iterdir()), [])

    def test_entry_point_calls_packaged_launcher_once(self):
        with TemporaryDirectory() as other, chdir(other), patch.object(app, "main") as start:
            runpy.run_path(str(ROOT / "main.py"), run_name="__main__")
            start.assert_called_once_with()
