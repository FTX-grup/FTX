"""Dropdown behavior without creating a window or loading any game files."""
import tkinter as tk
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch

from launcher.ui import version_dropdown
from launcher.ui.version_dropdown import VersionDropdown, _matches


class DropdownTests(unittest.TestCase):
    def setUp(self):
        self.app, self.anchor, self.select = Mock(), Mock(), Mock()
        self.app.winfo_rooty.return_value = 100
        self.app.winfo_height.return_value = 840
        self.anchor.winfo_rooty.return_value = 480
        self.anchor.winfo_height.return_value = 63
        # Use an actual Tcl variable to exercise the write trace without Tk.
        self.tcl = tk.Tcl()
        with patch.object(version_dropdown, "ctk") as ctk, patch.object(
            version_dropdown, "StringVar", return_value=tk.StringVar(master=self.tcl)
        ):
            ctk.CTkButton.side_effect = lambda *args, **kwargs: Mock()
            ctk.CTkLabel.side_effect = lambda *args, **kwargs: Mock()
            self.menu = VersionDropdown(self.app, self.anchor, self.select)

    def test_prefers_exact_dotted_version_and_preserves_compact_search(self):
        items = [{"id": name} for name in ("1.21.5", "1.2.1", "1.21")]
        self.assertEqual(_matches(items, "1.21"), [items[2], items[0]])
        self.assertEqual(_matches(items, "1.2.1"), [items[1]])
        self.assertEqual(_matches(items, "121"), items)
        self.menu.set_items(items, set())
        self.menu.open()
        self.menu.search_variable.set("1.21")
        self.menu.hint.place_forget.assert_called_once()
        self.menu._select_first_match(None)
        self.select.assert_called_once_with("1.21")
        self.assertFalse(self.menu.is_open)

    def test_one_render_and_relative_position_when_reopening(self):
        for _ in range(2):
            self.menu.open()
            self.menu.overlay.place.assert_called_with(in_=self.anchor, rely=1, y=6, anchor="nw")
            self.menu.close()
        self.assertEqual(self.menu.overlay.configure.call_count, 2)
        self.anchor.winfo_rooty.return_value = 720
        self.menu.open()
        self.menu.overlay.place.assert_called_with(in_=self.anchor, rely=0, y=-6, anchor="sw")

    def test_real_button_press_release_order(self):
        self.menu.toggle()
        self.menu._close_on_outside_click(SimpleNamespace(widget=f"{self.anchor}.!label"))
        self.menu.toggle()
        self.assertFalse(self.menu.is_open)
        self.menu.toggle()
        self.menu._close_on_outside_click(SimpleNamespace(widget=f"{self.menu.overlay}.!entry"))
        self.assertTrue(self.menu.is_open)
        self.menu._close_on_outside_click(SimpleNamespace(widget=".!other"))
        self.assertFalse(self.menu.is_open)

    def test_refresh_retains_empty_installed_set_and_displays_repair(self):
        installed = set()
        self.menu.set_items([{"id": "A"}, {"id": "B", "broken": True}], installed)
        installed.add("A")
        self.menu.open()
        first, second = self.menu.row_buttons[:2]
        self.assertEqual(first.configure.call_args.kwargs["text"], "✓  A")
        self.assertEqual(second.configure.call_args.kwargs["text"], "↻  B")
        second.configure.call_args.kwargs["command"]()
        self.select.assert_called_once_with("B")

    def test_no_search_matches_and_no_catalog_have_distinct_messages(self):
        self.menu.open()
        self.menu.set_items([{"id": "1.21"}], set())
        self.menu.search_variable.set("1.2.1")
        self.menu.empty_label.configure.assert_called_with(text="Ничего не найдено")
        self.menu._select_first_match(None)
        self.select.assert_not_called()
        self.menu.set_items([], set(), "Каталог недоступен")
        self.menu.empty_label.configure.assert_called_with(text="Каталог недоступен")

    def test_selection_stays_purple_when_scrolling_and_clearing_search(self):
        menu = self.menu
        items = [{"id": str(i)} for i in range(12)]
        menu.set_items(items, set(), selected_id="6")
        menu.open()
        self.app.winfo_containing.return_value = menu.overlay
        menu._on_mousewheel(SimpleNamespace(x_root=0, y_root=0, num="??", delta=-120))
        self.assertEqual((menu.start_index, menu.cursor), (5, 6))
        menu._move(1)
        colors = [row.configure.call_args.kwargs["fg_color"] for row in menu.row_buttons]
        self.assertEqual([i for i, color in enumerate(colors) if color == "#291B45"], [1])
        menu.search_variable.set("1")
        self.assertEqual(menu.visible_items[menu.cursor]["id"], "1")
        menu.search_variable.set("")
        self.assertEqual((menu.start_index, menu.cursor), (4, 6))

    def test_selection_near_list_edges_and_after_catalog_arrives(self):
        menu = self.menu
        menu.open()
        items = [{"id": str(i)} for i in range(8)]
        for selected, start in ((7, 5), (0, 0), (1, 0), (4, 2)):
            menu.set_items(items, set(), selected_id=str(selected))
            self.assertEqual((menu.start_index, menu.cursor), (start, selected))
            self.assertEqual(menu.row_buttons[selected - start].configure.call_args.kwargs["text"], str(selected))

    def test_wheel_only_scrolls_inside_and_stops_at_last_page(self):
        self.menu.set_items([{"id": str(i)} for i in range(6)], set())
        self.menu.open()
        wheel = SimpleNamespace(x_root=0, y_root=0, num="??", delta=-120)
        self.app.winfo_containing.return_value = self.anchor
        self.menu._on_mousewheel(wheel)
        self.assertEqual(self.menu.start_index, 0)
        self.app.winfo_containing.return_value = self.menu.overlay
        for _ in range(2):
            self.menu._on_mousewheel(wheel)
        self.assertEqual(self.menu.start_index, 1)
        self.menu._on_mousewheel(SimpleNamespace(x_root=0, y_root=0, num=4, delta=0))
        self.assertEqual(self.menu.start_index, 0)
