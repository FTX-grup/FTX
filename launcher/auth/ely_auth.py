"""Ely.by launcher authentication: https://docs.ely.by/ru/minecraft-auth.html"""

from dataclasses import dataclass, field
from typing import Any
from uuid import UUID, uuid4

import requests

from launcher.i18n import tr


class ElyError(Exception):
    """An error safe to show in the launcher."""


class TwoFactorRequired(ElyError):
    """The player needs to enter a fresh authenticator code."""


class SessionExpired(ElyError):
    """The saved session can no longer be used."""


@dataclass(frozen=True)
class ElySession:
    username: str
    uuid: str
    access_token: str = field(repr=False)
    client_token: str = field(repr=False)


def _post(action: str, payload: dict[str, str], *, with_code: bool = False) -> dict[str, Any]:
    try:
        response = requests.post(
            f"https://authserver.ely.by/auth/{action}",
            json=payload,
            timeout=(5, 12),
            allow_redirects=False,
        )
    except requests.RequestException:
        raise ElyError(tr("ely_connection")) from None

    status = response.status_code
    if status == 429:
        raise ElyError(tr("ely_rate_limit"))
    if action == "invalidate" and status in (200, 204) and not response.content.strip():
        return {}
    if status not in (200, 400, 401, 403):
        raise ElyError(tr("ely_unavailable"))
    try:
        data = response.json()
    except ValueError:
        raise ElyError(tr("ely_response")) from None
    if not isinstance(data, dict):
        raise ElyError(tr("ely_response"))
    if status == 200 and not data.get("error"):
        return data
    if action == "refresh":
        raise SessionExpired(tr("ely_expired"))
    if action == "authenticate":
        if data.get("errorMessage") == "Account protected with two factor auth.":
            raise TwoFactorRequired(tr("ely_two_factor"))
        if with_code and status == 401:
            raise TwoFactorRequired(tr("ely_invalid_code"))
        raise ElyError(tr("ely_credentials"))
    raise ElyError(tr("ely_logout_failed"))


def _session(data: dict[str, Any], client_token: str) -> ElySession:
    profile = data.get("selectedProfile")
    token = data.get("accessToken")
    if not isinstance(profile, dict) or data.get("clientToken") != client_token:
        raise ElyError(tr("ely_profile_missing"))
    name = profile.get("name")
    for value in (name, token):
        if not isinstance(value, str) or not value or not value.isprintable() or " " in value:
            raise ElyError(tr("ely_invalid_session"))
    try:
        player_id = UUID(profile["id"]).hex
    except (KeyError, AttributeError, TypeError, ValueError):
        raise ElyError(tr("ely_invalid_id")) from None
    return ElySession(name, player_id, token, client_token)


def authenticate(login: str, password: str, code: str = "") -> ElySession:
    login, code = login.strip(), code.strip()
    if not login or not password:
        raise ElyError(tr("ely_sign_in_required"))
    if code and not (len(code) == 6 and code.isascii() and code.isdigit()):
        raise TwoFactorRequired(tr("ely_digits"))
    client_token = str(uuid4())
    payload = {
        "username": login,
        "password": f"{password}:{code}" if code else password,
        "clientToken": client_token,
    }
    data = _post("authenticate", payload, with_code=bool(code))
    return _session(data, client_token)


def refresh(session: ElySession) -> ElySession:
    data = _post("refresh", {"accessToken": session.access_token, "clientToken": session.client_token})
    updated = _session(data, session.client_token)
    if updated.uuid != session.uuid:
        raise SessionExpired(tr("ely_profile_changed"))
    return updated


def invalidate(session: ElySession) -> None:
    """End only this launcher's session, leaving other devices signed in."""
    _post("invalidate", {"accessToken": session.access_token, "clientToken": session.client_token})
