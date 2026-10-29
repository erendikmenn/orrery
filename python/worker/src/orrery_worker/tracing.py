"""The evaluator run tree of a job (docs/architecture.md section 10).

Each execution is traced in the workspace's ``evaluators`` project: a
``chain`` run named after the evaluator, whose id (and trace id) is the
job's deterministic evaluator run id, starting at the job's first lease
(so every attempt names the same run identity), with every LLM call as an
``llm`` child carrying the provider's token usage and the model (so
orrery prices it). Runs carry ``extra.metadata.orrery_job_id``, which
rules skip, so a rule on the ``evaluators`` project cannot feed itself.

The tree is ingested in one LangSmith batch: the root's create and an
update with its outputs (a later attempt's create of the same root is a
duplicate and dropped; its update wins), and each call as a complete
create.
"""

from __future__ import annotations

import datetime
import time
import uuid
from dataclasses import dataclass, field
from typing import Any

from orrery_worker.jobs import JobError
from orrery_worker.llm import ChatResult, LLMProvider

UTC = datetime.UTC


def now() -> datetime.datetime:
    """The current UTC time."""
    return datetime.datetime.now(UTC)


def _iso(moment: datetime.datetime) -> str:
    return moment.astimezone(UTC).strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def _segment(moment: datetime.datetime, run_id: str) -> str:
    """A ``dotted_order`` segment (LangSmith's format)."""
    return moment.astimezone(UTC).strftime("%Y%m%dT%H%M%S%fZ") + run_id


def uuid7() -> str:
    """A time-ordered UUID (v7) for a child run."""
    millis = time.time_ns() // 1_000_000
    random = uuid.uuid4().int & ((1 << 74) - 1)
    value = (millis & ((1 << 48) - 1)) << 80
    value |= 0x7 << 76
    value |= (random >> 62) << 64
    value |= 0b10 << 62
    value |= random & ((1 << 62) - 1)
    return str(uuid.UUID(int=value))


@dataclass
class Call:
    """One LLM call of an execution."""

    run_id: str
    started: datetime.datetime
    ended: datetime.datetime
    messages: list[dict[str, Any]]
    params: dict[str, Any]
    result: ChatResult | None = None
    error: str | None = None


@dataclass
class EvaluatorTrace:
    """The run tree of one execution, built while it runs."""

    run_id: str
    """The root run (and trace) id: the job's evaluator run id."""
    name: str
    started: datetime.datetime
    project: str
    metadata: dict[str, Any]
    inputs: Any
    model: str | None = None
    project_id: str | None = None
    reference_example_id: str | None = None
    calls: list[Call] = field(default_factory=list)
    attempt: int | None = None
    attempt_started: datetime.datetime | None = None

    def batch(
        self, outputs: dict[str, Any] | None, error: str | None
    ) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
        """The batch's creates and updates."""
        project = (
            {"session_id": self.project_id} if self.project_id else {"session_name": self.project}
        )
        root_order = _segment(self.started, self.run_id)
        extra = {"metadata": self.metadata}
        root = {
            "id": self.run_id,
            "trace_id": self.run_id,
            "dotted_order": root_order,
            "name": self.name,
            "run_type": "chain",
            "start_time": _iso(self.started),
            "inputs": self.inputs,
            "extra": extra,
            **project,
        }
        posts: list[dict[str, Any]] = [root]
        for call in self.calls:
            outputs_of: dict[str, Any] | None = None
            if call.result is not None:
                usage = call.result.usage
                outputs_of = {
                    "choices": call.result.raw.get("choices"),
                    "usage_metadata": {
                        "input_tokens": usage.prompt_tokens,
                        "output_tokens": usage.completion_tokens,
                        "total_tokens": usage.prompt_tokens + usage.completion_tokens,
                    },
                }
            child: dict[str, Any] = {
                "id": call.run_id,
                "trace_id": self.run_id,
                "parent_run_id": self.run_id,
                "dotted_order": root_order + "." + _segment(call.started, call.run_id),
                "name": self.model or "chat_completion",
                "run_type": "llm",
                "start_time": _iso(call.started),
                "end_time": _iso(call.ended),
                "inputs": {"messages": call.messages},
                "extra": {
                    "metadata": {
                        "ls_model_name": self.model,
                        "ls_provider": "openai_compatible",
                        "ls_model_type": "chat",
                        **{
                            key: self.metadata[key]
                            for key in ("orrery_job_id", "orrery_target_job_id")
                            if key in self.metadata
                        },
                    },
                    "invocation_params": {"model": self.model, **call.params},
                },
                **project,
            }
            if outputs_of is not None:
                child["outputs"] = outputs_of
            if call.error is not None:
                child["error"] = call.error
            posts.append(child)
        end: dict[str, Any] = {
            "id": self.run_id,
            "trace_id": self.run_id,
            "dotted_order": root_order,
            "end_time": _iso(now()),
            **project,
            "extra": extra,
        }
        if self.attempt is not None:
            # Attempt errors are immutable trace history. The logical
            # root publishes its latest outcome as one replaceable payload,
            # since a null/omitted error cannot clear a previous event.
            attempt_id = uuid7()
            attempt_started = self.attempt_started or self.started
            attempt_run = {
                **root,
                "id": attempt_id,
                "parent_run_id": self.run_id,
                "dotted_order": root_order + "." + _segment(attempt_started, attempt_id),
                "name": f"{self.name} attempt {self.attempt}",
                "start_time": _iso(attempt_started),
                "end_time": end["end_time"],
            }
            if outputs is not None:
                attempt_run["outputs"] = outputs
            if error is not None:
                attempt_run["error"] = error
            posts.append(attempt_run)
            outputs = {**(outputs or {}), "outcome": "error" if error else "success"}
            if error is not None:
                outputs["error"] = error
            error = None
        if outputs is not None:
            end["outputs"] = outputs
        if error is not None:
            end["error"] = error
        if self.reference_example_id is not None:
            for run in [*posts, end]:
                run["reference_example_id"] = self.reference_example_id
        return posts, [end]


class TracingLLM:
    """An :class:`LLMProvider` that records every call into a trace."""

    def __init__(self, inner: LLMProvider, trace: EvaluatorTrace) -> None:
        self._inner = inner
        self._trace = trace

    async def chat(
        self,
        messages: list[dict[str, Any]],
        *,
        max_tokens: int | None = None,
        temperature: float | None = None,
        response_format: dict[str, Any] | None = None,
        top_p: float | None = None,
        seed: int | None = None,
        stop: list[str] | None = None,
    ) -> ChatResult:
        """One chat completion, recorded."""
        params: dict[str, Any] = {}
        if max_tokens is not None:
            params["max_tokens"] = max_tokens
        if temperature is not None:
            params["temperature"] = temperature
        if response_format is not None:
            params["response_format"] = {"type": response_format.get("type")}
        options: dict[str, Any] = {}
        for name, value in (("top_p", top_p), ("seed", seed), ("stop", stop)):
            if value is not None:
                params[name] = value
                options[name] = value
        call = Call(
            run_id=uuid7(),
            started=now(),
            ended=now(),
            messages=messages,
            params=params,
        )
        self._trace.calls.append(call)
        try:
            result = await self._inner.chat(
                messages,
                max_tokens=max_tokens,
                temperature=temperature,
                response_format=response_format,
                **options,
            )
        except JobError as error:
            call.ended = now()
            call.error = str(error)
            raise
        call.ended = now()
        call.result = result
        return result
