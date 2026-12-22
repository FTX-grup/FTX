"""Download and verify the client library used by Ely.by."""

import hashlib
from http.client import HTTPException
from pathlib import Path
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener

from launcher.core.file_storage import atomic_file
from launcher.i18n import tr

_VERSION = "1.2.8"
_NAME = f"authlib-injector-{_VERSION}.jar"
_URL = f"https://github.com/yushijinhun/authlib-injector/releases/download/v{_VERSION}/{_NAME}"
_SIZE = 349681
_SHA256 = "9c7f4343e6c82034958ffb48c14a2cb0c85928be7283103ce17da00c6d5a7b10"


class _HTTPSRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if urlsplit(newurl).scheme != "https":
            raise RuntimeError(tr("ely_redirect"))
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def _verified(data: bytes) -> bool:
    return len(data) == _SIZE and hashlib.sha256(data).hexdigest() == _SHA256


def _download() -> bytes:
    request = Request(_URL, headers={"User-Agent": "FTX/1.0"})
    try:
        with build_opener(_HTTPSRedirect).open(request, timeout=20) as response:
            data = response.read(_SIZE + 1)
    except (OSError, HTTPException, ValueError) as error:
        raise RuntimeError(tr("ely_download_failed")) from error
    if not _verified(data):
        raise RuntimeError(tr("ely_integrity"))
    return data


def ensure_agent(minecraft_dir: Path) -> Path:
    """Return an absolute JAR path, checking even a previously cached file."""
    target = minecraft_dir.absolute() / "libraries" / "moe" / "yushi" / "authlib-injector" / _VERSION / _NAME
    try:
        if target.is_file():
            with target.open("rb") as cached:
                if _verified(cached.read(_SIZE + 1)):
                    return target
        data = _download()
        with atomic_file(target) as output:
            output.write(data)
    except OSError as error:
        raise RuntimeError(tr("ely_library_io")) from error
    return target
