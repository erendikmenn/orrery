import sys
from pathlib import Path

import pytest

from orrery_worker.evaluators import sandbox

# The fake orrery is a helper module of these tests.
sys.path.insert(0, str(Path(__file__).parent))


@pytest.fixture
def anyio_backend() -> str:
    """The worker runs on asyncio."""
    return "asyncio"


@pytest.fixture(autouse=True)
def code_sandbox_policy(monkeypatch: pytest.MonkeyPatch) -> sandbox.SandboxPolicy:
    """Code evaluators run as this host allows (ADR 0043): network-isolated
    where the kernel offers it, else the weaker sandbox, as
    ``ORRERY_WORKER_ALLOW_WEAK_CODE_SANDBOX=true`` would allow. Without it
    every test that runs code would meet the refusal on macOS and kernels
    before 6.7; tests of the isolation or the refusal set their own policy."""
    policy = sandbox.policy_for(allow_weak=True)
    monkeypatch.setattr(sandbox, "_configured", policy)
    return policy
