"""Load disk and network snapshots independently with a bounded number of workers."""
from __future__ import annotations

import logging
import threading
from collections.abc import Callable
from dataclasses import dataclass

from launcher.core.java_manager import JavaManager
from launcher.core.minecraft_backend import MinecraftBackend
from launcher.core.modpacks import PackStore
from launcher.core.version_catalog import Entry, VersionCatalog
from launcher.downloads.loaders import PackRuntime

log = logging.getLogger("ftx")


@dataclass(frozen=True)
class Scan:
    catalog: VersionCatalog
    preferred: str
    manual_java: str


class CatalogService:
    """Only the event thread replaces a request or starts a follow-up worker."""

    def __init__(self, backend: MinecraftBackend, java: JavaManager, packs: PackStore,
                 post: Callable, publish: Callable, migration_warning: Callable[[], None]):
        self.backend, self.java, self.packs = backend, java, packs
        self.post, self.publish = post, publish
        self.migration_warning = migration_warning
        self._migrate = True
        self._local: Scan | None = None
        self._remote: Scan | None = None
        self._closed = threading.Event()

    def close(self) -> None:
        self._closed.set()

    def refresh(self, catalog: VersionCatalog, preferred: str, manual_java: str) -> None:
        scan = Scan(catalog, preferred, manual_java)
        start_local, start_remote = self._local is None, self._remote is None
        self._local = self._remote = scan
        if start_local:
            self._start(scan, True)
        if start_remote:
            self._start(scan, False)

    def _start(self, scan: Scan, local: bool) -> None:
        def worker() -> None:
            try:
                if local:
                    entries, failed = self._read_local(scan)
                else:
                    entries, failed = self.backend.versions(True), False
            except InterruptedError:
                entries, failed = [], True
            except Exception as error:
                log.warning("Catalog refresh failed: %s", type(error).__name__)
                entries, failed = [], True
            self.post(self._finish, scan, local, entries, failed)

        name = "ftx-local-versions" if local else "ftx-remote-versions"
        threading.Thread(target=worker, daemon=True, name=name).start()

    def _finish(self, scan: Scan, local: bool, entries: list[Entry], failed: bool) -> None:
        if self._closed.is_set():
            return
        latest = self._local if local else self._remote
        if latest is not scan:
            if latest:
                self._start(latest, local)
            return
        if local:
            self._local = None
        else:
            self._remote = None
        self.publish(scan.catalog, local, entries, failed)

    def _read_local(self, scan: Scan) -> tuple[list[Entry], bool]:
        def check() -> None:
            if self._closed.is_set() or self._local is not scan:
                raise InterruptedError

        failed = False
        packs = []
        try:
            if self._migrate:
                self._migrate = False
                if self.packs.rename_legacy_folders():
                    self.post(self.migration_warning)
            packs = self.packs.entries(check=check)
        except InterruptedError:
            raise
        except Exception as error:
            log.warning("Modpack catalog: %s", type(error).__name__)
            failed = True

        runtime = PackRuntime(self.packs.runtime, scan.manual_java)
        for item in sorted(packs, key=lambda entry: entry["id"] != scan.preferred):
            check()
            if item.get("issue"):
                continue
            try:
                item["installed"] = runtime.ready(item["pack"], check)
            except InterruptedError:
                raise
            except ValueError:
                item["java_invalid"] = bool(scan.manual_java)
            except (OSError, RuntimeError, KeyError, TypeError) as error:
                log.warning("Modpack runtime: %s", type(error).__name__)
                item["broken"] = True

        checked = {}

        def with_java(games: list[Entry]) -> list[Entry]:
            result = []
            for item in games:
                check()
                version = item["id"]
                if not item.get("installed"):
                    result.append(item)
                    continue
                if version not in checked:
                    try:
                        candidate = self.java.best_for_version(version, scan.manual_java, check=check)
                    except InterruptedError:
                        raise
                    except (ValueError, OSError, RuntimeError):
                        candidate = None
                    checked[version] = bool(candidate)
                if checked[version]:
                    result.append(item)
                else:
                    flag = "java_invalid" if scan.manual_java else "java_missing"
                    result.append({**item, "installed": False, flag: True})
            return result

        def preview(games: list[Entry]) -> None:
            self.post(self.publish, scan.catalog, True, packs + with_java(games), failed)

        try:
            games = self.backend.scan_versions(scan.preferred, preview, check)
            return packs + with_java(games), failed
        except InterruptedError:
            raise
        except Exception as error:
            log.warning("Local versions: %s", type(error).__name__)
            return packs, True
