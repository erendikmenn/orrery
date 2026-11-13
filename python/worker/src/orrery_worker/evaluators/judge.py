"""LLM-as-judge (docs/architecture.md section 10, ADR 0016).

One chat completion through orrery's LLM proxy with the rendered prompt,
asking for a JSON object of the evaluator's output schema
(``response_format`` ``json_schema``, strict; or JSON mode with the schema
in the instructions, when the evaluator asks for it or the provider
refused ``json_schema``). The answer is validated against the schema: an
answer that does not parse or fit is an evaluator error, with no repair
loop. Each property becomes a feedback entry (a boolean or number is the
score, a string the value), except the ``comment_field``, whose text is
every entry's comment.
"""

from __future__ import annotations

import json
from typing import Any

from orrery_worker.evaluators.results import (
    EvaluatorError,
    FeedbackResult,
    cut,
    finite,
    sendable,
)
from orrery_worker.evaluators.templates import render
from orrery_worker.llm import ChatResult, LLMProvider, ProviderRefusedError

#: The completion limit of a judge that sets none.
DEFAULT_MAX_TOKENS = 1024


def output_schema(config: dict[str, Any]) -> dict[str, Any]:
    """The answer's JSON Schema as sent to the provider: strict (every
    property required, no other), properties in the evaluator's order."""
    schema = config["output_schema"]
    properties: dict[str, Any] = schema["properties"]
    strict: dict[str, Any] = {"type": "object"}
    for key in ("title", "description"):
        if key in schema:
            strict[key] = schema[key]
    strict["properties"] = properties
    strict["required"] = list(properties)
    strict["additionalProperties"] = False
    return strict


def _instructions(schema: dict[str, Any]) -> str:
    return (
        "Answer with one JSON object and nothing else, matching this JSON Schema:\n"
        + json.dumps(schema, ensure_ascii=False)
    )


def _with_instructions(
    messages: list[dict[str, Any]], schema: dict[str, Any]
) -> list[dict[str, Any]]:
    """``messages`` with the JSON-mode instructions as a last system
    message."""
    return [*messages, {"role": "system", "content": _instructions(schema)}]


def _strip_fence(text: str) -> str:
    """The text inside one surrounding Markdown code fence, if any."""
    stripped = text.strip()
    if stripped.startswith("```") and stripped.endswith("```") and len(stripped) >= 6:
        inner = stripped[3:-3]
        newline = inner.find("\n")
        if newline != -1 and inner[:newline].strip().lower() in ("", "json"):
            inner = inner[newline + 1 :]
        return inner.strip()
    return stripped


def _check(name: str, spec: dict[str, Any], value: Any) -> None:
    kind = spec.get("type")
    bad = None
    if kind == "boolean":
        if not isinstance(value, bool):
            bad = "a boolean"
    elif kind in ("number", "integer"):
        numeric = isinstance(value, int | float) and not isinstance(value, bool)
        if not numeric or not finite(value):
            bad = "a number"
        elif kind == "integer" and not float(value).is_integer():
            bad = "an integer"
        elif "minimum" in spec and value < spec["minimum"]:
            bad = f"at least {spec['minimum']}"
        elif "maximum" in spec and value > spec["maximum"]:
            bad = f"at most {spec['maximum']}"
    elif kind == "string":
        if not isinstance(value, str):
            bad = "a string"
        elif "enum" in spec and value not in spec["enum"]:
            bad = "one of " + ", ".join(spec["enum"])
    if bad is not None:
        raise EvaluatorError(
            "the judge's answer does not fit its output schema",
            f"The judge's answer for {name!r} must be {bad}.",
        )


def parse_answer(content: str, config: dict[str, Any]) -> list[FeedbackResult]:
    """The feedback of a judge's answer ``content``, validated against the
    evaluator's output schema."""
    try:
        answer = json.loads(_strip_fence(content))
    except (ValueError, RecursionError):
        # RecursionError: nesting past the parser's limit (CWE-674).
        raise EvaluatorError(
            "the judge's answer is not valid JSON",
            "The judge's answer is not valid JSON: " + cut(content, 2_000),
        ) from None
    properties: dict[str, Any] = config["output_schema"]["properties"]
    if not isinstance(answer, dict):
        raise EvaluatorError(
            "the judge's answer is not a JSON object",
            "The judge's answer is not a JSON object: " + cut(content, 2_000),
        )
    missing = [name for name in properties if name not in answer]
    extra = [name for name in answer if name not in properties]
    if missing or extra:
        parts = []
        if missing:
            parts.append("lacks " + ", ".join(missing))
        if extra:
            parts.append("has unexpected " + ", ".join(str(e) for e in extra))
        raise EvaluatorError(
            "the judge's answer does not fit its output schema",
            "The judge's answer " + " and ".join(parts) + ".",
        )
    for name, spec in properties.items():
        _check(name, spec, answer[name])
    comment_field = config.get("comment_field")
    comment = answer.get(comment_field) if comment_field else None
    results = []
    for name, spec in properties.items():
        if name == comment_field:
            continue
        value = answer[name]
        if spec.get("type") == "string":
            results.append(FeedbackResult(key=name, value=value, comment=comment))
        else:
            results.append(FeedbackResult(key=name, score=value, comment=comment))
    return sendable(results, "the judge's answer is not valid JSON")


async def run_judge(
    config: dict[str, Any], context: dict[str, Any], llm: LLMProvider
) -> list[FeedbackResult]:
    """Runs the judge of ``config`` on the run whose values are
    ``context`` (template roots) with ``llm`` (the job's model)."""
    messages = [
        {"role": message["role"], "content": render(message["content"], context)}
        for message in config["messages"]
    ]
    schema = output_schema(config)
    max_tokens = config.get("max_tokens") or DEFAULT_MAX_TOKENS
    temperature = config.get("temperature")
    answer: ChatResult
    if config.get("response_format", "json_schema") == "json_schema":
        try:
            answer = await llm.chat(
                messages,
                max_tokens=max_tokens,
                temperature=temperature,
                response_format={
                    "type": "json_schema",
                    "json_schema": {"name": "evaluation", "strict": True, "schema": schema},
                },
            )
        except ProviderRefusedError:
            # The provider refused structured outputs: once more in JSON
            # mode (not a repair loop: the first call had no answer).
            answer = await llm.chat(
                _with_instructions(messages, schema),
                max_tokens=max_tokens,
                temperature=temperature,
                response_format={"type": "json_object"},
            )
    else:
        answer = await llm.chat(
            _with_instructions(messages, schema),
            max_tokens=max_tokens,
            temperature=temperature,
            response_format={"type": "json_object"},
        )
    return parse_answer(answer.content, config)
