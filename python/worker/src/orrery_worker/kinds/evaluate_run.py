"""``evaluate_run``: one run, one evaluator (docs/architecture.md
section 5.4, ADR 0016).

The job reads the evaluator revision its payload names (or the
definition a dry run carries), the run and its reference example with its
job key; runs the judge through the LLM proxy or the code in its sandbox;
ingests the execution's run tree into the ``evaluators`` project; writes
one feedback entry per result on the run (its id the job's deterministic
one, so a retry overwrites, its ``source_run_id`` the evaluator run); and
returns the feedback ids and the evaluator run.

Evaluator errors become error feedback on every key and fail the job
without a retry; transient failures are retried, and on the job's last
attempt they are written as error feedback too. A dry run writes no
feedback and returns what it would have written, evaluator errors
included.
"""

from __future__ import annotations

import datetime
import json
import logging
from asyncio import CancelledError, sleep
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any

from orrery_worker.evaluators.judge import run_judge
from orrery_worker.evaluators.results import (
    EvaluatorError,
    FeedbackResult,
    errors_for,
    from_code,
    previews,
)
from orrery_worker.evaluators.sandbox import current_policy, run_code
from orrery_worker.job_api import JobApi
from orrery_worker.jobs import (
    FatalError,
    JobError,
    OrreryUnavailableError,
    PersistenceError,
    RetryableError,
)
from orrery_worker.llm import CredentialUnusableError, LeaseEndedError, ProviderRefusedError
from orrery_worker.tracing import EvaluatorTrace, TracingLLM, now

if TYPE_CHECKING:
    from orrery_worker.registry import JobContext

log = logging.getLogger("orrery_worker.evaluate_run")

#: The kinds this worker evaluates with (decision evaluators come later,
#: docs/architecture.md section 16.2).
KINDS = ("llm_judge", "code")


@dataclass(frozen=True)
class Evaluator:
    """The evaluator definition a job evaluates with."""

    id: str | None
    revision: int | None
    name: str
    kind: str
    config: dict[str, Any]
    feedback_keys: list[str]


async def _evaluator(api: JobApi, reference: dict[str, Any]) -> Evaluator:
    definition = reference.get("definition")
    if isinstance(definition, dict):
        return Evaluator(
            id=None,
            revision=None,
            name=str(definition["name"]),
            kind=str(definition["kind"]),
            config=json.loads(definition["config_json"]),
            feedback_keys=[str(k) for k in definition["feedback_keys"]],
        )
    revision = await api.evaluator(str(reference["id"]), int(reference["revision"]))
    return Evaluator(
        id=str(revision["evaluator_id"]),
        revision=int(revision["revision"]),
        name=str(revision["name"]),
        kind=str(revision["kind"]),
        config=dict(revision["config"]),
        feedback_keys=[str(k) for k in revision["feedback_keys"]],
    )


def _context(run: dict[str, Any], example: dict[str, Any] | None) -> dict[str, Any]:
    """The template roots: a root without a value is absent."""
    context: dict[str, Any] = {"metadata": run.get("metadata") or {}}
    if run.get("inputs") is not None:
        context["inputs"] = run["inputs"]
    if run.get("outputs") is not None:
        context["outputs"] = run["outputs"]
    if example is not None and example.get("outputs") is not None:
        context["reference_outputs"] = example["outputs"]
    return context


async def _execute(
    evaluator: Evaluator,
    run: dict[str, Any],
    example: dict[str, Any] | None,
    llm: TracingLLM,
) -> list[FeedbackResult]:
    config = evaluator.config
    if evaluator.kind == "llm_judge":
        try:
            return await run_judge(config, _context(run, example), llm)
        except ProviderRefusedError as error:
            raise EvaluatorError(
                "the provider refused the judge's request", f"The provider refused: {error}"
            ) from None
    if evaluator.kind == "code":
        result = await run_code(
            str(config["source"]),
            run,
            example,
            timeout_seconds=int(config.get("timeout_seconds", 30)),
            memory_mb=int(config.get("memory_mb", 512)),
        )
        return from_code(result, evaluator.feedback_keys)
    raise FatalError(f"this worker does not run {evaluator.kind} evaluators")


def _feedback_body(
    result: FeedbackResult,
    target: dict[str, Any],
    evaluator_run: str,
    evaluator: Evaluator,
    payload: dict[str, Any],
    job_id: str,
) -> dict[str, Any]:
    extra: dict[str, Any] = {
        "evaluator": {"id": evaluator.id, "revision": evaluator.revision, "name": evaluator.name},
        "job_id": job_id,
    }
    if payload.get("rule_id"):
        extra["rule_id"] = payload["rule_id"]
        extra["trigger"] = "rule"
    elif payload.get("experiment_id"):
        extra["trigger"] = "runner"
    else:
        extra["trigger"] = "manual"
    if payload.get("experiment_id"):
        extra["experiment_id"] = payload["experiment_id"]
    if result.is_error:
        extra["error"] = True
    body: dict[str, Any] = {
        "run_id": target["id"],
        "trace_id": target["trace_id"],
        "project_id": target["project_id"],
        "key": result.key,
        "source_run_id": evaluator_run,
        "extra": extra,
    }
    if result.score is not None:
        body["score"] = result.score
    if result.value is not None:
        body["value"] = result.value
    if result.comment is not None:
        body["comment"] = result.comment
    return body


async def evaluate_run(ctx: JobContext) -> dict[str, Any]:
    """Runs the job; the result is ``EvaluateRunResult``."""
    try:
        return await _evaluate_run(ctx)
    except EvaluatorError as error:
        # One raised outside the evaluation itself (the evaluator is gone,
        # orrery refused the feedback): the job fails, without a retry.
        raise FatalError(f"evaluator error: {error.public}") from None


async def _persist[T](
    call: Callable[[], Awaitable[T]], primary: JobError | None, operation: str
) -> T:
    """Retry a failed evaluation's deterministic writes under its live lease.
    The runtime heartbeat cancels this task when the lease ends. Successful
    evaluations retain the normal job retry path for unavailable writes."""
    for attempt in range(3):
        try:
            return await call()
        except LeaseEndedError:
            raise
        except (EvaluatorError, JobError) as failure:
            if primary is None:
                raise
            if isinstance(primary, LeaseEndedError):
                raise primary from None
            if not isinstance(failure, RetryableError) or attempt == 2:
                raise PersistenceError.for_primary(primary, operation, failure) from None
            delay = min(10.0, max(0.5 * 2**attempt, failure.retry_after or 0.0))
            await sleep(delay)
    raise AssertionError("persistence retry loop exhausted without an outcome")


async def _evaluate_run(ctx: JobContext) -> dict[str, Any]:
    job = ctx.job
    payload = job.payload
    api = JobApi(ctx.api, ctx.url)
    target: dict[str, Any] = payload["run"]
    evaluator_run = str(payload["evaluator_run_id"])
    dry_run = bool(payload.get("dry_run"))
    attempt_started = now()
    started = job.first_leased_at or attempt_started

    evaluator = await _evaluator(api, payload["evaluator"])
    trace = EvaluatorTrace(
        run_id=evaluator_run,
        attempt=job.attempt,
        attempt_started=attempt_started,
        name=evaluator.name,
        started=started.astimezone(datetime.UTC),
        project=str(payload.get("evaluators_project") or "evaluators"),
        metadata={
            "orrery_job_id": job.id,
            "orrery_evaluator_id": evaluator.id,
            "orrery_evaluator_revision": evaluator.revision,
            "orrery_rule_id": payload.get("rule_id"),
            "target_run_id": target["id"],
            "experiment": payload.get("experiment_id"),
            "dry_run": dry_run,
        },
        inputs={"run_id": target["id"], "trace_id": target["trace_id"]},
        model=evaluator.config.get("model") if evaluator.kind == "llm_judge" else None,
    )
    if evaluator.kind == "code":
        # How this worker runs code: network-isolated, weak or refused (ADR 0043).
        trace.metadata["orrery_code_sandbox"] = current_policy().state
    example_ref = payload.get("example")
    if isinstance(example_ref, dict):
        trace.inputs["example_id"] = example_ref["id"]
        trace.metadata["reference_example_id"] = example_ref["id"]

    results: list[FeedbackResult] = []
    error: EvaluatorError | None = None
    transient: JobError | None = None
    try:
        run = await api.run(str(target["id"]), str(target["trace_id"]))
        example = None
        if isinstance(example_ref, dict):
            example = await api.example(
                str(example_ref["dataset_id"]), str(example_ref["id"]), example_ref.get("version")
            )
        results = await _execute(evaluator, run, example, TracingLLM(ctx.llm, trace))
    except EvaluatorError as failure:
        error = failure
    except CredentialUnusableError as failure:
        # Data model 12.1 row 12: the run keeps a record of why it has no score.
        error = EvaluatorError("the provider credential is unusable", str(failure))
    except RetryableError as failure:
        # orrery's own unavailability consumes no attempt (ADR 0039): never
        # the last one, so it never turns into error feedback.
        if (
            isinstance(failure, OrreryUnavailableError)
            or job.consumed < job.max_attempts
            or dry_run
        ):
            transient = failure
        else:
            # The last attempt: the run gets error feedback after all.
            error = EvaluatorError(f"evaluator unavailable: {failure}", str(failure))
            transient = failure

    if error is not None:
        results = errors_for(evaluator.feedback_keys, error)

    # K3: persisting a failed evaluation must not change whether its
    # failure consumed an attempt. A successful evaluation still requires
    # every write before it can complete.
    primary_failure: JobError | None = (
        FatalError(f"evaluator error: {error.public}")
        if error is not None and not dry_run
        else transient
    )

    async def write_results() -> list[str]:
        return [
            await api.feedback(
                _feedback_body(result, target, evaluator_run, evaluator, payload, job.id)
            )
            for result in results
        ]

    ids: list[str] = []
    cancelled = False
    try:
        if not dry_run and (transient is None or error is not None):
            try:
                ids = await _persist(write_results, primary_failure, "evaluator feedback")
            except (EvaluatorError, FatalError) as rejection:
                if isinstance(rejection, (LeaseEndedError, PersistenceError)):
                    raise
                error = (
                    rejection
                    if isinstance(rejection, EvaluatorError)
                    else EvaluatorError("orrery refused the evaluator's feedback", str(rejection))
                )
                if primary_failure is None:
                    primary_failure = FatalError(f"evaluator error: {error.public}")
                # A rejected result invalidates the whole evaluation. These
                # deterministic entries also replace any earlier successes.
                results = errors_for(evaluator.feedback_keys, error)
                ids = await _persist(write_results, primary_failure, "evaluator feedback")
            if error is None:
                returned = {result.key for result in results}
                for key in evaluator.feedback_keys:
                    if key not in returned:
                        await api.remove_feedback(job.idempotency_key, key)
    except CancelledError:
        cancelled = True
        raise
    except LeaseEndedError as failure:
        transient = primary_failure = failure
        raise
    except JobError as failure:
        transient = primary_failure = failure
        raise
    finally:
        # Trace the outcome after feedback validation, once per attempt.
        if not cancelled:
            outputs = {"results": previews(results)} if results else None
            trace_error = (
                error.detail if error is not None else (str(transient) if transient else None)
            )
            if isinstance(transient, PersistenceError):
                trace_error = str(transient)
            posts, patches = trace.batch(outputs, trace_error)

            async def write_trace() -> None:
                await api.ingest(posts, patches)

            await _persist(write_trace, primary_failure, "evaluator trace")
    if transient is not None and error is None:
        raise transient

    if dry_run:
        return {
            "feedback_ids": [],
            "evaluator_run_id": evaluator_run,
            "feedback": previews(results),
        }
    if error is not None:
        log.info(
            "evaluator error",
            extra={"job_id": job.id, "error": error.public, "feedback": len(ids)},
        )
        raise FatalError(f"evaluator error: {error.public}")
    return {"feedback_ids": ids, "evaluator_run_id": evaluator_run}
