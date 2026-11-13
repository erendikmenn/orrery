"""The worker's settings, from the environment.

Every setting is an ``ORRERY_WORKER_*`` variable. The token is a secret:
it is never printed, logged or put in an exception message.
"""

from __future__ import annotations

import os
import socket
from collections.abc import Mapping
from dataclasses import dataclass, field

DEFAULT_URL = "http://127.0.0.1:8484"


class SettingsError(ValueError):
    """An invalid setting; the message names it, never its value."""


def _int(env: Mapping[str, str], name: str, default: int, low: int, high: int) -> int:
    text = env.get(name)
    if text is None or text.strip() == "":
        return default
    try:
        value = int(text)
    except ValueError:
        raise SettingsError(f"{name} must be a whole number") from None
    if not low <= value <= high:
        raise SettingsError(f"{name} must be between {low} and {high}")
    return value


def _bool(env: Mapping[str, str], name: str) -> bool:
    text = (env.get(name) or "").strip().lower()
    if text in ("", "0", "false", "no"):
        return False
    if text in ("1", "true", "yes"):
        return True
    raise SettingsError(f"{name} must be true or false")


def _default_worker_id() -> str:
    host = "".join(c if c.isalnum() or c in "._-" else "-" for c in socket.gethostname())
    return f"{host[:96] or 'worker'}-{os.getpid()}"


@dataclass(frozen=True)
class Settings:
    """What the worker needs to run."""

    url: str
    """orrery's base URL (the worker API is under ``/api/v1/worker``)."""
    token: str = field(repr=False)
    """The worker token (``orrw_...``). Never log it."""
    worker_id: str
    """This process's id, unique among the processes sharing the token."""
    concurrency: int = 4
    """Jobs run at once."""
    kinds: tuple[str, ...] = ()
    """The kinds to lease; every registered kind when empty."""
    lease_seconds: int = 60
    """The length of a lease (heartbeats extend it every third of it)."""
    wait_seconds: int = 20
    """How long a lease request long-polls."""
    shutdown_grace_seconds: int = 10
    """How long a shutdown lets jobs in flight finish before failing and
    releasing them."""
    http_timeout_seconds: int = 30
    """The timeout of worker API calls (a long poll adds its wait)."""
    llm_timeout_seconds: int = 150
    """The timeout of one call through the LLM proxy."""
    log_format: str = "text"
    """``text`` or ``json``."""
    allow_weak_code_sandbox: bool = False
    """Whether code evaluators run where the kernel cannot isolate their
    network (ADR 0043); refused there otherwise."""

    @property
    def api(self) -> str:
        """The orrery API's base URL."""
        return f"{self.url}/api/v1"

    @property
    def llm_base_url(self) -> str:
        """The LLM proxy's OpenAI-compatible base URL."""
        return f"{self.url}/api/v1/worker/llm"

    @classmethod
    def from_env(cls, env: Mapping[str, str] | None = None) -> Settings:
        """The settings of ``env`` (the process environment by default)."""
        env = os.environ if env is None else env
        url = (env.get("ORRERY_WORKER_URL") or DEFAULT_URL).strip().rstrip("/")
        if not url.startswith(("http://", "https://")):
            raise SettingsError("ORRERY_WORKER_URL must be an http:// or https:// URL")
        token = (env.get("ORRERY_WORKER_TOKEN") or "").strip()
        if not token.startswith("orrw_"):
            raise SettingsError(
                "ORRERY_WORKER_TOKEN must be a worker token (orrw_...; "
                "`orrery admin create-worker-token`)"
            )
        worker_id = (env.get("ORRERY_WORKER_ID") or "").strip() or _default_worker_id()
        if len(worker_id) > 128 or not all(c.isalnum() or c in "._:@/-" for c in worker_id):
            raise SettingsError(
                "ORRERY_WORKER_ID must be 1 to 128 letters, digits and ._:@/- characters"
            )
        kinds = tuple(
            kind.strip()
            for kind in (env.get("ORRERY_WORKER_KINDS") or "").split(",")
            if kind.strip()
        )
        log_format = (env.get("ORRERY_WORKER_LOG_FORMAT") or "text").strip()
        if log_format not in ("text", "json"):
            raise SettingsError("ORRERY_WORKER_LOG_FORMAT must be text or json")
        return cls(
            url=url,
            token=token,
            worker_id=worker_id,
            concurrency=_int(env, "ORRERY_WORKER_CONCURRENCY", 4, 1, 32),
            kinds=kinds,
            lease_seconds=_int(env, "ORRERY_WORKER_LEASE_SECONDS", 60, 10, 600),
            wait_seconds=_int(env, "ORRERY_WORKER_WAIT_SECONDS", 20, 0, 20),
            shutdown_grace_seconds=_int(env, "ORRERY_WORKER_SHUTDOWN_GRACE_SECONDS", 10, 0, 300),
            http_timeout_seconds=_int(env, "ORRERY_WORKER_HTTP_TIMEOUT_SECONDS", 30, 1, 300),
            llm_timeout_seconds=_int(env, "ORRERY_WORKER_LLM_TIMEOUT_SECONDS", 150, 1, 900),
            log_format=log_format,
            allow_weak_code_sandbox=_bool(env, "ORRERY_WORKER_ALLOW_WEAK_CODE_SANDBOX"),
        )
