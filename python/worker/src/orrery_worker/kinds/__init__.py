"""The job kinds this package runs."""

from __future__ import annotations

from typing import TYPE_CHECKING

from orrery_worker.kinds.credential_check import credential_check
from orrery_worker.kinds.evaluate_run import evaluate_run
from orrery_worker.kinds.run_experiment_target import run_experiment_target

if TYPE_CHECKING:
    from orrery_worker.registry import Registry


def register_builtin(registry: Registry) -> None:
    """Registers every built-in kind on ``registry``."""
    registry.register("credential_check", credential_check)
    registry.register("evaluate_run", evaluate_run)
    registry.register("run_experiment_target", run_experiment_target)
