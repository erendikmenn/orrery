"""``orrery-worker``: runs the eval worker until SIGTERM or Ctrl-C."""

from __future__ import annotations

import asyncio
import logging
import signal
import sys

from orrery_worker.evaluators import sandbox
from orrery_worker.logs import configure
from orrery_worker.registry import default_registry
from orrery_worker.runtime import Worker
from orrery_worker.settings import Settings, SettingsError

log = logging.getLogger("orrery_worker")


def _code_sandbox(settings: Settings) -> None:
    """Decides how code evaluators run here and says so: a warning when
    they are refused or run without network isolation, else whether UDP is
    closed too (ADR 0043)."""
    policy = sandbox.configure(settings.allow_weak_code_sandbox)
    if policy.refusal is not None:
        log.warning("code evaluators are refused", extra={"error": policy.refusal})
    elif not policy.isolate_network:
        log.warning(
            f"code evaluators run without network isolation ({sandbox.ALLOW_WEAK_SETTING})",
            extra={"error": sandbox.network_gap()},
        )
    elif policy.empty_network:
        log.info("code evaluators run network-isolated, UDP closed")
    else:
        log.info(
            "code evaluators run network-isolated, UDP open",
            extra={"error": sandbox.empty_network_gap()},
        )


async def _run(settings: Settings) -> None:
    _code_sandbox(settings)
    stop = asyncio.Event()
    loop = asyncio.get_running_loop()
    for signum in (signal.SIGTERM, signal.SIGINT):
        loop.add_signal_handler(signum, stop.set)
    worker = Worker(settings, default_registry())
    await worker.run(stop)


def main() -> None:
    """The console script."""
    try:
        settings = Settings.from_env()
    except SettingsError as error:
        print(f"orrery-worker: {error}", file=sys.stderr)
        sys.exit(2)
    configure(settings.log_format)
    try:
        asyncio.run(_run(settings))
    except ValueError as error:
        log.error("the worker cannot start", extra={"error": str(error)})
        sys.exit(2)


if __name__ == "__main__":
    main()
