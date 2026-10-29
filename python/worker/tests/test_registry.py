from typing import Any

import pytest

from orrery_worker.registry import JobContext, Registry, default_registry


async def handler(context: JobContext) -> dict[str, Any]:
    return {}


def test_kinds_register_once_as_identifiers() -> None:
    registry = Registry()

    @registry.kind("evaluate_run")
    async def evaluate(context: JobContext) -> dict[str, Any]:
        return {}

    registry.register("credential_check", handler)
    assert registry.kinds == ["credential_check", "evaluate_run"]
    assert registry.handler("evaluate_run") is evaluate
    assert registry.handler("other") is None
    with pytest.raises(ValueError, match="registered already"):
        registry.register("credential_check", handler)
    for bad in ["", "Kind", "a-b", "1x"]:
        with pytest.raises(ValueError, match="lowercase identifier"):
            registry.register(bad, handler)


def test_the_default_registry_runs_credential_checks_and_evaluations() -> None:
    assert default_registry().kinds == ["credential_check", "evaluate_run", "run_experiment_target"]
