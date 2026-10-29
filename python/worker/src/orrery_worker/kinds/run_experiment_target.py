"""One pinned example/repetition through the LLM proxy (ADR 0017).

Only a known final outcome is ingested. Transient failures leave no sticky
error on the deterministic run id, so a later attempt can succeed cleanly.
"""

from __future__ import annotations

import json
from typing import TYPE_CHECKING, Any

from orrery_worker.evaluators.results import EvaluatorError
from orrery_worker.evaluators.templates import render
from orrery_worker.job_api import JobApi
from orrery_worker.jobs import FatalError
from orrery_worker.llm import ProviderRefusedError
from orrery_worker.tracing import EvaluatorTrace, TracingLLM, now

if TYPE_CHECKING:
    from orrery_worker.registry import JobContext

# Leave space for roles, JSON escaping and parameters inside the proxy's
# 4 MiB body limit. Expansion stops while rendering, before joining copies.
MAX_PROMPT_BYTES = 512 * 1024


async def run_experiment_target(ctx: JobContext) -> dict[str, Any]:
    """Returns the root run id, including deterministic target errors."""
    payload = ctx.job.payload
    target = json.loads(payload["target_json"])
    if target.get("kind") != "chat_completion":
        raise FatalError("this worker does not run this experiment target kind")
    api = JobApi(ctx.api, ctx.url)
    reference = payload["example"]
    try:
        example = await api.example(reference["dataset_id"], reference["id"], reference["version"])
    except EvaluatorError as failure:
        raise FatalError(failure.public) from None
    trace = EvaluatorTrace(
        run_id=payload["run_id"],
        name="experiment target",
        started=ctx.job.first_leased_at or now(),
        project="",
        project_id=payload["experiment_id"],
        reference_example_id=reference["id"],
        metadata={"orrery_target_job_id": ctx.job.id, "repetition": payload["repetition"]},
        inputs=example.get("inputs"),
        model=target["model"],
    )
    outputs: dict[str, Any] | None = None
    error: str | None = None
    try:
        context = {"inputs": example.get("inputs"), "metadata": example.get("metadata") or {}}
        remaining = MAX_PROMPT_BYTES
        messages: list[dict[str, Any]] = []
        for template in target["messages"]:
            content = render(template["content"], context, max_bytes=remaining)
            remaining -= len(content.encode("utf-8"))
            messages.append({"role": template["role"], "content": content})
        result = await TracingLLM(ctx.llm, trace).chat(
            messages,
            max_tokens=target.get("max_tokens", 1024),
            temperature=target.get("temperature"),
            top_p=target.get("top_p"),
            seed=target.get("seed"),
            stop=target.get("stop"),
        )
        outputs = {"output": result.content}
    except EvaluatorError as failure:
        error = failure.detail
    except ProviderRefusedError as failure:
        error = str(failure)
    # Retryable errors, lease loss and worker failures escape before any
    # event is written. Completion enqueues evaluations on the Rust side.
    posts, patches = trace.batch(outputs, error)
    await api.ingest(posts, patches)
    completed = {"run_id": trace.run_id}
    if error is not None:
        completed["error"] = error
    return completed
