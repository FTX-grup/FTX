"""FTX interface language shared by the window and its background tasks."""
from __future__ import annotations

import json
from pathlib import Path

LANGUAGES = {"ru": "Русский", "en": "English"}
DEFAULT_LANGUAGE = "ru"
_LOCALES = Path(__file__).resolve().parent / "locales"
_MESSAGES = {
    code: json.loads((_LOCALES / f"{code}.json").read_text(encoding="utf-8"))
    for code in LANGUAGES
}
_language = DEFAULT_LANGUAGE


def set_language(code: str) -> None:
    global _language
    _language = code if code in LANGUAGES else DEFAULT_LANGUAGE


def tr(key: str, **values: object) -> str:
    template = _MESSAGES[_language][key]
    return template.format(**values) if values else template
