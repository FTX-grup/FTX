"""Keep every launcher message available in both languages with the same arguments."""
import ast
import json
import unittest
from pathlib import Path
from string import Formatter
from tempfile import TemporaryDirectory

from launcher.core.config_manager import ConfigManager
from launcher.core.launch_tasks import GameExit, Progress
from launcher.core.modpacks import Pack
from launcher.core.version_catalog import VersionCatalog
from launcher.i18n import _MESSAGES, DEFAULT_LANGUAGE, LANGUAGES, set_language, tr


def fields(message: str) -> set[str]:
    return {field for _, field, _, _ in Formatter().parse(message) if field is not None}


class TranslationTests(unittest.TestCase):
    def setUp(self):
        self.addCleanup(set_language, DEFAULT_LANGUAGE)

    def test_all_keys_and_arguments_match_their_call_sites(self):
        expected = _MESSAGES["ru"]
        for code in LANGUAGES:
            messages = _MESSAGES[code]
            self.assertEqual(messages.keys(), expected.keys())
            for key, text in messages.items():
                self.assertTrue(text.strip(), (code, key))
                self.assertEqual(fields(text), fields(expected[key]), (code, key))
                if code == "en":
                    self.assertNotRegex(text, "[а-яА-ЯёЁ]")

        used = set()
        for path in (Path(__file__).resolve().parents[1] / "launcher").rglob("*.py"):
            tree = ast.parse(path.read_text(encoding="utf-8"))
            for node in ast.walk(tree):
                if not isinstance(node, ast.Call) or not isinstance(node.func, ast.Name) or node.func.id != "tr":
                    continue
                key = node.args[0].value
                used.add(key)
                self.assertEqual({kw.arg for kw in node.keywords}, fields(expected[key]), (path, node.lineno))
        self.assertEqual(used, expected.keys())

    def test_default_invalid_and_saved_language(self):
        root = Path(self.enterContext(TemporaryDirectory()))
        path = root / "config.json"
        for value in (None, {}, "unsupported"):
            path.write_text(json.dumps({"language": value, "nickname": "Player_1"}))
            self.assertEqual(ConfigManager(path).load()["language"], "ru")
        manager = ConfigManager(path)
        manager.load()
        manager.save({"language": "en"})
        config = ConfigManager(path).load()
        self.assertEqual(config["language"], "en")
        self.assertEqual(config["nickname"], "Player_1")

    def test_worker_errors_and_catalog_follow_language_changes(self):
        catalog = VersionCatalog()
        catalog.set_local([{"id": "game", "installed": True}, {"id": "broken", "broken": True}])
        set_language("en")
        self.assertEqual(catalog.action("game", False), "Play")
        self.assertEqual(catalog.action("broken", False), "Repair")
        self.assertEqual(catalog.action("game", True), "Sign in to Ely.by")
        self.assertEqual(Progress().snapshot(), ("Preparing…", 0))
        self.assertIn("exited with code 7", str(GameExit(7, None)))
        with self.assertRaisesRegex(ValueError, "modpack name"):
            Pack("", "1.21")
        self.assertIn("1.21", tr("choose_profile", version="1.21"))
        set_language("ru")
        self.assertEqual(catalog.action("game", False), "Играть")
        self.assertEqual(catalog.action("broken", False), "Восстановить")
