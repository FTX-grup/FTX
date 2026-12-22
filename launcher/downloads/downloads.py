"""Timed, cancellable transfers shared by the Minecraft and Java installers."""
from __future__ import annotations

import hashlib
import time
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor, as_completed
from functools import lru_cache
from io import BytesIO
from pathlib import Path
from queue import Empty, SimpleQueue
from threading import Event, Lock
from typing import Any, BinaryIO

import requests

from launcher.core.file_storage import atomic_file
from launcher.i18n import tr

Callbacks = dict[str, Callable[..., None]]
Spec = dict[str, Any]


def noop(*_: Any) -> None:
    pass


@lru_cache(maxsize=16384)
def _digest(path: Path, algorithm: str, _size: int, _modified: int, _created: int) -> str:
    """Reuse checksums across versions only while the file remains unchanged."""
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, algorithm).hexdigest()


def matches(path: Path, spec: Spec) -> bool:
    try:
        info = path.stat()
        if info.st_size != spec.get("size", info.st_size):
            return False
        if spec.get("sha1") or spec.get("sha512"):
            for name in ("sha1", "sha512"):
                if spec.get(name) and _digest(path, name, info.st_size, info.st_mtime_ns, info.st_ctime_ns) != spec[name]:
                    return False
            return True
        return info.st_size > 0 and path.is_file()
    except OSError:
        return False


def _transfer(session: requests.Session, spec: Spec, output: BinaryIO, check: Callable[[], None]) -> None:
    size = spec.get("size")
    urls = spec.get("mirrors") or [spec["url"]]
    attempts = max(3, len(urls))
    for attempt in range(attempts):
        check()
        output.seek(0)
        output.truncate()
        hashes = {name: hashlib.new(name) for name in ("sha1", "sha512") if spec.get(name)}
        try:
            with session.get(urls[attempt % len(urls)], timeout=(5, 10), stream=True) as response:
                response.raise_for_status()
                for chunk in response.iter_content(64 * 1024):
                    check()
                    if size is not None and output.tell() + len(chunk) > size:
                        raise requests.RequestException(tr("oversize_download"))
                    output.write(chunk)
                    for digest in hashes.values():
                        digest.update(chunk)
            check()
            if ((size is not None and output.tell() != size)
                    or any(h.hexdigest() != spec[name] for name, h in hashes.items())):
                raise requests.RequestException(tr("download_integrity"))
            return
        except requests.RequestException as error:
            check()
            status = error.response.status_code if error.response is not None else None
            if attempt + 1 == attempts or (len(urls) == 1 and status and status < 500 and status not in (408, 429)):
                raise
            time.sleep(min(1, 0.25 * (2 ** attempt)))


def fetch_bytes(spec: Spec, check: Callable[[], None] = noop) -> bytes:
    """Read small catalog or manifest files; large binaries stream to disk."""
    with requests.Session() as session, BytesIO() as output:
        _transfer(session, spec, output, check)
        return output.getvalue()


def download_files(files: dict[Path, Spec], status: str, callback: Callbacks) -> None:
    """Only queue missing or damaged files. Each worker reuses its own connections."""
    check = callback.get("checkCancelled", noop)
    pending = SimpleQueue()
    for path, spec in files.items():
        check()
        if not matches(path, spec):
            pending.put((path, spec))
    total = pending.qsize()
    if not total:
        return
    callback.get("setStatus", noop)(status)
    callback.get("setMax", noop)(total)
    progress = callback.get("setProgress", noop)
    lock = Lock()
    stopped = Event()
    count = 0

    def check_transfer() -> None:
        if stopped.is_set():
            raise InterruptedError
        check()

    def worker() -> None:
        nonlocal count
        with requests.Session() as session:
            while not stopped.is_set():
                check()
                try:
                    path, spec = pending.get_nowait()
                except Empty:
                    return
                with atomic_file(path) as output:
                    _transfer(session, spec, output, check_transfer)
                with lock:
                    count += 1
                    progress(count)

    workers = min(total, 8)
    with ThreadPoolExecutor(max_workers=workers, thread_name_prefix="ftx-download") as pool:
        futures = [pool.submit(worker) for _ in range(workers)]
        try:
            for future in as_completed(futures):
                future.result()
        finally:
            stopped.set()
