"""Catalog snapshots and the single decision used by both the view and launcher."""
from __future__ import annotations

from collections import Counter
from dataclasses import dataclass
from datetime import UTC, datetime
from enum import Enum, auto
from typing import Any

from launcher.i18n import tr


class LaunchAction(Enum):
    SHOW_ALL = auto()
    CHOOSE = auto()
    RETRY = auto()
    CHECK = auto()
    DOWNLOAD = auto()
    INSTALL_JAVA = auto()
    CONFIGURE_JAVA = auto()
    PREPARE_PACK = auto()
    REPAIR = auto()
    SIGN_IN = auto()
    PLAY = auto()
    RESOLVE = auto()
    OPEN_FOLDER = auto()

    @property
    def label(self) -> str:
        return {
            self.SHOW_ALL: tr("show_all"),
            self.CHOOSE: tr("choose_version"),
            self.RETRY: tr("retry"),
            self.CHECK: tr("checking"),
            self.DOWNLOAD: tr("download"),
            self.INSTALL_JAVA: tr("java_setup"),
            self.CONFIGURE_JAVA: tr("java_configure"),
            self.PREPARE_PACK: tr("prepare_pack"),
            self.REPAIR: tr("repair"),
            self.SIGN_IN: tr("ely_login"),
            self.PLAY: tr("play"),
            self.RESOLVE: tr("pack_resolve"),
            self.OPEN_FOLDER: tr("pack_open_folder"),
        }[self]


Entry = dict[str, Any]


@dataclass(frozen=True)
class CatalogChoice:
    version: str
    action: LaunchAction
    notice: str


class VersionCatalog:
    def __init__(self) -> None:
        self.local: dict[str, Entry] = {}
        self.remote: dict[str, Entry] = {}
        self.reading = True
        self.fetching = True
        self.local_error = False
        self.remote_error = False
        self.conflicts: dict[str, list[Entry]] = {}

    def set_local(self, entries: list[Entry], failed: bool = False) -> None:
        counts = Counter(item["id"] for item in entries)
        self.local = {}
        self.conflicts = {}
        for entry in entries:
            uid = entry["id"]
            if counts[uid] > 1 and entry.get("type") == "pack":
                # Never bind a persisted pack ID to one of several world folders.
                # Use temporary, distinct menu keys until the user chooses a copy.
                name = entry["folder"].parent.name
                entry = {**entry, "issue": "duplicate", "installed": False,
                         "id": f"{uid}:{name}", "original_id": uid, "label": f"⚠  {name}"}
                self.conflicts.setdefault(uid, []).append(entry)
            self.local[entry["id"]] = entry
        self.reading = False
        self.local_error = failed

    def set_remote(self, entries: list[Entry], failed: bool = False) -> None:
        self.remote = {entry["id"]: entry for entry in entries}
        self.fetching = False
        self.remote_error = failed

    def items(self, snapshots: bool, installed_only: bool) -> list[Entry]:
        versions = {} if installed_only else self.remote.copy()
        for version, local in self.local.items():
            if installed_only and not local.get("installed"):
                continue
            if local.get("broken") and version in self.remote:
                versions[version] = {**self.remote[version], **local}
            else:
                versions[version] = local
        oldest = datetime.min.replace(tzinfo=UTC)
        visible = [v for v in versions.values() if snapshots or v.get("type") != "snapshot"]
        return sorted(visible, key=lambda v: (v.get("type") == "pack", v.get("releaseTime", oldest)), reverse=True)

    def choice(self, items: list[Entry], preferred: str, current: str,
               installed_only: bool, needs_login: bool) -> CatalogChoice:
        """Use a single decision for the button text, enabled state and command."""
        version = self.select(items, preferred, current)
        notice = self.notice
        if version:
            action = self.decision(version, needs_login)
            entry = self.local.get(version, {})
            if action == LaunchAction.OPEN_FOLDER:
                notice = tr("pack_invalid_metadata")
            elif action == LaunchAction.RESOLVE:
                notice = tr("pack_conflict")
            elif entry.get("problem_mod"):
                notice = tr("pack_problem", file=entry["problem_mod"])
            elif action == LaunchAction.PREPARE_PACK:
                notice = tr("pack_not_ready")
        elif installed_only and (not items or preferred in self.local):
            action, notice = LaunchAction.SHOW_ALL, tr("filter_on")
        elif preferred.startswith("pack:"):
            notice = tr("pack_conflict") if preferred in self.conflicts else tr("pack_missing")
            action = LaunchAction.CHOOSE if items else LaunchAction.RETRY
        else:
            action = LaunchAction.RETRY if notice else LaunchAction.CHECK
        return CatalogChoice(version, action, notice)

    def select(self, items: list[Entry], preferred: str, current: str) -> str:
        """Keep explicit choices stable regardless of the order of disk and HTTP responses."""
        ids = {item["id"] for item in items}
        if current in ids and self.local.get(current, {}).get("issue") in ("duplicate", "invalid"):
            return current
        if preferred in ids:
            return preferred
        if preferred.startswith("pack:"):
            # A vanished, filtered or ambiguous world must never silently fall back to another.
            return ""
        if current in ids:
            return current
        local = [item for item in items if item["id"] in self.local]
        for group in (local, items):
            for item in group:
                if item.get("type") == "release" and not item.get("broken"):
                    return item["id"]
        return items[0]["id"] if items else ""

    @property
    def notice(self) -> str:
        if self.conflicts:
            return tr("pack_conflict")
        if self.local_error:
            return tr("catalog_local_error")
        if self.remote_error:
            return tr("catalog_remote_error")
        return ""

    def empty_text(self, installed_only: bool) -> str:
        if self.reading or (self.fetching and not installed_only):
            return tr("versions_loading")
        if self.local_error or (self.remote_error and not installed_only):
            return tr("versions_unavailable")
        return tr("versions_not_installed") if installed_only else tr("versions_empty")

    def decision(self, version: str, needs_login: bool) -> LaunchAction:
        entry = self.local.get(version, {})
        issue = entry.get("issue")
        if issue == "duplicate" or version in self.conflicts:
            return LaunchAction.RESOLVE
        if issue == "invalid":
            return LaunchAction.OPEN_FOLDER
        if entry.get("checking"):
            return LaunchAction.CHECK
        if issue == "missing_mod" or entry.get("broken"):
            return LaunchAction.REPAIR
        if entry.get("java_invalid"):
            return LaunchAction.CONFIGURE_JAVA
        if entry.get("java_missing"):
            return LaunchAction.INSTALL_JAVA
        if entry.get("installed"):
            return LaunchAction.SIGN_IN if needs_login else LaunchAction.PLAY
        if entry.get("type") == "pack":
            return LaunchAction.PREPARE_PACK
        return LaunchAction.DOWNLOAD

    def action(self, version: str, needs_login: bool) -> str:
        return self.decision(version, needs_login).label
