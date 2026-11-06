"""TEN-019: wrong secrets cannot reveal whether a key is revoked or expired."""

from __future__ import annotations

import datetime as dt
import time
import uuid
from typing import Any

import pytest

from orrery_e2e import api
from orrery_e2e.secrets import SecretText

pytestmark = pytest.mark.e2e


def _create(auth: tuple[str, str, str], expiry: str | None = None) -> tuple[str, SecretText]:
    __tracebackhide__ = True
    created = api.post(
        auth[0],
        "/api-keys",
        {"name": f"indistinguishable-{uuid.uuid4().hex}", "expires_at": expiry},
        key=auth[1],
    )
    return created["id"], SecretText(created["key"])


def _error(endpoint: str, credential: SecretText) -> dict[str, Any]:
    __tracebackhide__ = True
    with pytest.raises(api.ApiError) as error:
        api.get(endpoint, "/projects", key=credential)
    assert error.value.status == 401
    body = dict(error.value.body["error"])
    assert body["code"] == "unauthorized"
    assert body["message"]
    # Request IDs identify requests, not authentication outcomes.
    body.pop("request_id", None)
    return body


def test_acceptance_key_rejection_does_not_reveal_revocation_or_expiry(
    auth_orrery: tuple[str, str, str],
) -> None:
    live = _create(auth_orrery)
    revoked = _create(auth_orrery)
    expiration = dt.datetime.now(dt.UTC) + dt.timedelta(seconds=2)
    expired = _create(auth_orrery, expiration.isoformat())
    owner = api.get(auth_orrery[0], "/projects", key=auth_orrery[1])
    try:
        assert api.get(auth_orrery[0], "/projects", key=live[1]) == owner
        assert api.get(auth_orrery[0], "/projects", key=expired[1]) == owner
        api.delete(auth_orrery[0], f"/api-keys/{revoked[0]}", key=auth_orrery[1])
        while dt.datetime.now(dt.UTC) <= expiration:
            time.sleep(0.05)
        wrong = SecretText(live[1][:17] + "A" * 43)
        unknown = SecretText("orr_abcdefgh2345_" + "A" * 43)
        baseline = _error(auth_orrery[0], unknown)
        for credential in [
            wrong,
            SecretText(revoked[1][:17] + "A" * 43),
            SecretText(expired[1][:17] + "A" * 43),
        ]:
            assert _error(auth_orrery[0], credential) == baseline
        # A caller holding the actual secret may learn its terminal state.
        assert _error(auth_orrery[0], revoked[1])["code"] == "unauthorized"
        assert _error(auth_orrery[0], expired[1])["code"] == "unauthorized"
        assert api.get(auth_orrery[0], "/projects", key=live[1]) == owner
    finally:
        for key_id in [live[0], revoked[0], expired[0]]:
            api.delete(auth_orrery[0], f"/api-keys/{key_id}", key=auth_orrery[1])
