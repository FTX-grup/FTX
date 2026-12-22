"""Launcher preferences. Reading never writes or migrates user data."""
from __future__ import annotations

import json
import os
import re
from pathlib import Path
from tempfile import NamedTemporaryFile
from typing import Any

from launcher.core.file_storage import atomic_file, directory_lock
from launcher.core.memory import RamLimits, installed_ram_mb
from launcher.i18n import DEFAULT_LANGUAGE, LANGUAGES, tr
from launcher.paths import CONFIG_PATH


class ConfigManager:
    DEFAULTS = {
        "language": DEFAULT_LANGUAGE,
        "nickname": "Player",
        "account_mode": "offline",
        "last_version": "",
        "show_snapshots": False,
        "show_installed_only": False,
        "java_mode": "auto",
        "java_path": "",
        "profiles": {},
    }

    def __init__(self, path: Path = CONFIG_PATH) -> None:
        self.path = path
        self.warning = ""
        self.ram = RamLimits(installed_ram_mb())
        self.unreadable = False
        self._invalid: bytes | None = None

    @staticmethod
    def validate_nickname(value: Any) -> None:
        if not isinstance(value, str) or not re.fullmatch(r"[A-Za-z0-9_]{1,16}", value):
            raise ValueError(tr("invalid_nickname"))

    def _normalize(self, raw: dict[str, Any]) -> dict[str, Any]:
        data = {**self.DEFAULTS, **raw}
        for key in ("java_path", "last_version", "nickname", "language"):
            if not isinstance(data[key], str):
                data[key] = self.DEFAULTS[key]
        if data["language"] not in LANGUAGES:
            data["language"] = DEFAULT_LANGUAGE
        for key in ("show_snapshots", "show_installed_only"):
            value = data[key]
            data[key] = value is True or (isinstance(value, str) and value.lower() == "true")
        data["account_mode"] = "ely" if data["account_mode"] == "ely" else "offline"
        try:
            mb = int(data.get("ram_mb"))
        except (TypeError, ValueError, OverflowError):
            mb = 0
        # Older configs stored 4096 even if the user never changed the slider.
        auto = mb <= 0 or data.get("ram_auto", mb == 4096) is True
        data["ram_auto"] = auto
        data["ram_mb"] = self.ram.default_mb if auto else self.ram.clamp(mb)
        if data["java_mode"] != "manual" or not data["java_path"].strip():
            data["java_mode"], data["java_path"] = "auto", ""
        profiles = data["profiles"]
        data["profiles"] = {
            key: mode for key, mode in profiles.items() if mode in ("shared", "separate")
        } if isinstance(profiles, dict) else {}
        return data

    def _read(self) -> tuple[dict[str, Any], bytes | None]:
        try:
            content = self.path.read_bytes()
        except FileNotFoundError:
            return self._normalize({}), None
        try:
            raw = json.loads(content.decode("utf-8-sig"))
            if not isinstance(raw, dict):
                raise ValueError
        except (ValueError, RecursionError):
            return self._normalize({}), content
        return self._normalize(raw), None

    def load(self) -> dict[str, Any]:
        self.warning, self.unreadable, self._invalid = "", False, None
        try:
            data, self._invalid = self._read()
        except OSError:
            self.unreadable = True
            self.warning = tr("settings_read_failed", path=self.path)
            return self._normalize({})
        if self._invalid is not None:
            self.warning = tr("settings_damaged")
        return data

    def apply_changes(self, current: dict[str, Any], values: dict[str, Any]) -> dict[str, Any]:
        """Apply a settings delta without mutating the input or touching disk."""
        merged = {**current, **values}
        if "profiles" in values:
            if not isinstance(values["profiles"], dict):
                raise ValueError(tr("settings_damaged"))
            merged["profiles"] = {**current.get("profiles", {}), **values["profiles"]}
        if "ram_mb" in values and "ram_auto" not in values:
            merged["ram_auto"] = False
        return self._normalize(merged)

    def save(self, values: dict[str, Any]) -> dict[str, Any]:
        """Apply only this action's edits to the latest committed settings."""
        with directory_lock(self.path.parent):
            try:
                current, invalid = self._read()
            except OSError:
                self.unreadable = True
                self.warning = tr("settings_read_failed", path=self.path)
                raise
            # Never silently replace damage that occurred since the last load.
            if invalid is not None and invalid != self._invalid:
                self.unreadable = True
                self.warning = tr("settings_damaged")
                raise ValueError(self.warning)
            updated = self.apply_changes(current, values)
            encoded = json.dumps(updated, ensure_ascii=False, allow_nan=False, indent=2).encode("utf-8")
            if invalid is not None:
                with NamedTemporaryFile(dir=self.path.parent, prefix="config-", suffix=".bak", delete=False) as backup:
                    backup.write(invalid)
                    backup.flush()
                    os.fsync(backup.fileno())
            with atomic_file(self.path) as temp:
                temp.write(encoded)
                temp.flush()
                os.fsync(temp.fileno())
            self.warning, self.unreadable, self._invalid = "", False, None
            return updated
