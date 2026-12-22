"""Exercise dialog actions without a display, files, Java or account requests."""
import unittest
from unittest.mock import Mock, patch

from launcher.auth.ely_auth import ElySession, TwoFactorRequired
from launcher.core.modpacks import Pack
from launcher.ui import launcher_settings
from launcher.ui.launcher_settings import ElyLoginPanel, SettingsModal


class SettingsTest(unittest.TestCase):
    def setUp(self):
        self.errors = self.enterContext(patch.object(launcher_settings.messagebox, "showerror"))
        self.closed = self.enterContext(patch.object(launcher_settings.ctk.CTkToplevel, "destroy"))
        self.worker = self.enterContext(patch.object(launcher_settings.threading, "Thread"))
        self.app = Mock(selected_version="1.21.11", ely_session=None, ely_active=False)
        self.app.post.side_effect = lambda handler, *args: handler(*args)
        self.app.save_settings.return_value = True
        dialog = self.dialog = object.__new__(SettingsModal)
        dialog.app = self.app
        dialog.original = {
            "language": "ru", "account_mode": "offline", "nickname": "Player",
            "ram_mb": 4096, "ram_auto": False, "profiles": {}, "java_path": "", "java_mode": "auto",
            "show_snapshots": False, "show_installed_only": False,
        }
        dialog.profile_changes = {}
        dialog.java_path = ""
        dialog._java_request = 0
        dialog.winfo_exists = Mock(return_value=True)
        dialog.java_info_label = Mock()
        dialog.folder_hint = Mock()
        dialog._show_tab = Mock()
        dialog.language = Mock()
        dialog.language.get.return_value = "English"
        dialog.java_info_label.cget.side_effect = {"wraplength": 235, "font": Mock(measure=len)}.__getitem__
        dialog.save_button = Mock()
        dialog.account_mode = Mock()
        dialog.account_mode.get.return_value = "Офлайн"
        dialog.nickname_entry = Mock()
        dialog.nickname_entry.get.return_value = "Player"
        dialog.ram_slider = Mock()
        dialog.ram_auto = False
        dialog.ram_slider.get.return_value = 4096
        dialog.snapshots_switch = dialog.installed_only_switch = Mock()
        dialog.snapshots_switch.get.return_value = False
        dialog.close_login = Mock()
        self.session = ElySession("Example", "dummy", "unused", "unused")

    def login_panel(self):
        panel = object.__new__(ElyLoginPanel)
        panel.settings = self.dialog
        panel.winfo_exists = Mock(return_value=True)
        panel._pending = Mock()
        for name in ("code", "code_row", "options", "message", "password", "remember"):
            setattr(panel, name, Mock())
        panel.remember.get.return_value = True
        return panel

    def test_changing_login_resets_second_factor(self):
        panel = self.login_panel()
        panel._finished(TwoFactorRequired("Введите код"))
        self.assertTrue(panel.needs_code)
        panel.code.delete.reset_mock()
        panel._login_changed()
        self.assertFalse(panel.needs_code)
        panel.code.delete.assert_called_once_with(0, "end")
        panel.code_row.pack_forget.assert_called_once()

    def test_login_is_immediate_and_unrelated_edits_stay_in_the_form(self):
        self.app.sign_in.return_value = True
        self.dialog.nickname_entry.get.return_value = "неверное имя"
        self.login_panel()._finished(self.session)
        self.app.sign_in.assert_called_once_with(self.session, True)
        self.dialog.close_login.assert_called_once()
        self.dialog.account_mode.set.assert_called_once_with("Ely.by")
        self.app.save_settings.assert_not_called()
        self.app.ely_session = self.session
        self.dialog.account_mode.get.return_value = "Ely.by"
        self.app.save_settings.side_effect = [False, True]
        self.dialog._save()
        self.closed.assert_not_called()
        self.assertEqual(self.dialog.original["account_mode"], "ely")
        self.dialog._save()
        self.closed.assert_called_once()
        self.app.save_settings.assert_called_with({"language": "en"})
        self.app.sign_in.assert_called_once()
        self.errors.assert_not_called()
        self.app.revoke_session.assert_not_called()

    def test_failed_login_commit_revokes_new_session_and_keeps_login_open(self):
        self.app.sign_in.return_value = False
        self.login_panel()._finished(self.session)
        self.dialog.close_login.assert_not_called()
        self.dialog.account_mode.set.assert_not_called()
        self.app.revoke_session.assert_called_once_with(self.session)
        self.app.save_settings.assert_not_called()

    def test_closing_settings_does_not_undo_sign_in(self):
        self.app.sign_in.return_value = True
        self.login_panel()._finished(self.session)
        self.dialog.destroy()
        self.app.sign_in.assert_called_once_with(self.session, True)
        self.app.revoke_session.assert_not_called()

    def test_sign_out_is_immediate_and_not_duplicated_by_save(self):
        self.app.sign_out.return_value = True
        self.dialog.original["account_mode"] = "ely"
        self.dialog._show_profile = Mock()
        self.dialog._sign_out()
        self.app.sign_out.assert_called_once()
        self.app.save_settings.assert_not_called()
        self.dialog._save()
        self.app.save_settings.assert_called_once_with({"language": "en"})

    def test_login_completed_after_cancel_is_discarded(self):
        panel = self.login_panel()
        panel.winfo_exists.return_value = False
        panel._finished(self.session)
        self.app.revoke_session.assert_called_once_with(self.session)
        self.app.sign_in.assert_not_called()

    def test_invalid_nickname_is_not_rewritten(self):
        self.dialog.nickname_entry.get.return_value = "Игрок"
        self.dialog._save()
        self.errors.assert_called_once()
        self.app.save_settings.assert_not_called()
        self.closed.assert_not_called()

    def test_late_automatic_result_cannot_replace_manual_choice(self):
        manager = self.app.java_manager
        manager.best_for_version.return_value = None
        manager.validate_manual.return_value = {"version": "Java 21", "path": "chosen"}
        self.dialog._check_java("")
        automatic = self.worker.call_args.kwargs["target"]
        self.dialog._check_java("chosen")
        manager.validate_manual.assert_not_called()
        self.worker.call_args.kwargs["target"]()
        automatic()
        self.dialog.java_info_label.configure.assert_called_with(text="Java 21\nchosen")
        self.dialog._save()
        self.assertEqual(self.app.save_settings.call_args.args[0]["java_path"], "chosen")

    def test_invalid_java_blocks_save_and_keeps_settings_open(self):
        self.app.java_manager.validate_manual.side_effect = ValueError("Нужна Java 21")
        self.dialog._check_java("invalid")
        self.worker.call_args.kwargs["target"]()
        self.dialog._save()
        self.errors.assert_called_once_with("FTX", "Нужна Java 21", parent=self.dialog)
        self.app.save_settings.assert_not_called()
        self.closed.assert_not_called()

    def test_pack_java_check_uses_base_game_and_pack_runtime(self):
        self.app.selected_version = "pack:example"
        self.app.catalog.local = {"pack:example": {"pack": Pack("Test", "1.21.4", "fabric", "0.20.1")}}
        with patch.object(launcher_settings, "JavaManager") as manager:
            manager.return_value.best_for_version.return_value = None
            self.dialog._check_java("")
            self.worker.call_args.kwargs["target"]()
            manager.assert_called_once_with(self.app.pack_store.runtime)
            manager.return_value.best_for_version.assert_called_once_with("1.21.4")
            self.assertEqual(self.dialog._validated_version, "1.21.4")

    def test_long_java_path_shortened_only_for_display(self):
        path = "D:/" + "directory/" * 60 + "bin/javaw.exe"
        self.app.java_manager.validate_manual.return_value = {"version": "Java 21", "path": path}
        self.dialog._check_java(path)
        self.worker.call_args.kwargs["target"]()
        label = self.dialog.java_info_label.configure.call_args.kwargs["text"]
        self.assertIn("…", label)
        self.dialog._save()
        self.assertEqual(self.app.save_settings.call_args.args[0]["java_path"], path)

    def test_changed_version_invalidates_pending_java_check(self):
        self.app.java_manager.validate_manual.return_value = {"version": "Java 21", "path": "chosen"}
        self.dialog._check_java("chosen")
        self.app.selected_version = "1.16.5"
        self.worker.call_args.kwargs["target"]()
        self.assertEqual(self.worker.call_count, 2)
        self.assertIsNone(self.dialog._validated_version)
