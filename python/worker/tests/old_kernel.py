"""A pytest plugin (``-p old_kernel``) that makes this host look like one
whose kernel cannot isolate a code evaluator's network, as macOS or Linux
before 6.7 (test_sandbox_network.py runs the sandbox's tests under it)."""

from __future__ import annotations

import pytest

from orrery_worker.evaluators import sandbox

GAP = "this kernel offers Landlock ABI 3 (simulated by the old_kernel plugin)"


def pytest_configure(config: pytest.Config) -> None:
    sandbox.network_gap = lambda: GAP  # type: ignore[assignment]
