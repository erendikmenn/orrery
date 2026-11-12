"""What a judge asks a model and how an answer maps to feedback, field by
field: its schema, its instructions, each validation message."""

from __future__ import annotations

import json
from typing import Any

import pytest

from orrery_worker.evaluators.judge import (
    DEFAULT_MAX_TOKENS,
    _check,
    _instructions,
    _strip_fence,
    _with_instructions,
    output_schema,
    parse_answer,
    run_judge,
)
from orrery_worker.evaluators.results import EvaluatorError, FeedbackResult
from orrery_worker.llm import ChatResult, ProviderRefusedError, Usage

pytestmark = pytest.mark.anyio

SCHEMA: dict[str, Any] = {
    "title": "t",
    "description": "d",
    "type": "object",
    "properties": {"score": {"type": "number"}, "note": {"type": "string"}},
}


def test_the_output_schema_is_strict_and_keeps_title_and_description() -> None:
    assert output_schema({"output_schema": SCHEMA}) == {
        "type": "object",
        "title": "t",
        "description": "d",
        "properties": {"score": {"type": "number"}, "note": {"type": "string"}},
        "required": ["score", "note"],
        "additionalProperties": False,
    }


def test_the_output_schema_leaves_out_what_is_absent() -> None:
    schema = {"properties": {"a": {"type": "boolean"}}}
    assert output_schema({"output_schema": schema}) == {
        "type": "object",
        "properties": {"a": {"type": "boolean"}},
        "required": ["a"],
        "additionalProperties": False,
    }


def test_the_instructions_ask_for_the_schema_as_json() -> None:
    assert _instructions({"title": "é"}) == (
        'Answer with one JSON object and nothing else, matching this JSON Schema:\n{"title": "é"}'
    )


def test_the_instructions_are_a_last_system_message() -> None:
    first = [{"role": "user", "content": "q"}]
    assert _with_instructions(first, {"a": 1}) == [
        {"role": "user", "content": "q"},
        {"role": "system", "content": _instructions({"a": 1})},
    ]


@pytest.mark.parametrize(
    ("text", "inner"),
    [
        ('{"a": 1}', '{"a": 1}'),
        ('  {"a": 1} \n', '{"a": 1}'),
        ('```json\n{"a": 1}\n```', '{"a": 1}'),
        ('```JSON\n{"a": 1}\n```', '{"a": 1}'),
        ('``` json \n{"a": 1}\n```', '{"a": 1}'),
        ('```\n{"a": 1}\n```', '{"a": 1}'),
        ('```{"a": 1}```', '{"a": 1}'),
        ('```py\n{"a": 1}\n```', 'py\n{"a": 1}'),
        ("``````", ""),
        ("`````", "`````"),
        ("```a", "```a"),
        ("a```", "a```"),
    ],
)
def test_a_fence_is_removed_when_it_surrounds_the_answer(text: str, inner: str) -> None:
    assert _strip_fence(text) == inner


def problem(spec: dict[str, Any], value: Any) -> str:
    with pytest.raises(EvaluatorError) as raised:
        _check("field", spec, value)
    assert raised.value.public == "the judge's answer does not fit its output schema"
    return raised.value.detail


@pytest.mark.parametrize(
    ("spec", "value", "expected"),
    [
        ({"type": "boolean"}, 1, "The judge's answer for 'field' must be a boolean."),
        ({"type": "number"}, "1", "The judge's answer for 'field' must be a number."),
        ({"type": "number"}, True, "The judge's answer for 'field' must be a number."),
        ({"type": "number"}, float("inf"), "The judge's answer for 'field' must be a number."),
        ({"type": "number"}, float("nan"), "The judge's answer for 'field' must be a number."),
        ({"type": "integer"}, True, "The judge's answer for 'field' must be a number."),
        ({"type": "integer"}, 1.5, "The judge's answer for 'field' must be an integer."),
        (
            {"type": "number", "minimum": 2},
            1,
            "The judge's answer for 'field' must be at least 2.",
        ),
        (
            {"type": "number", "maximum": 2},
            3,
            "The judge's answer for 'field' must be at most 2.",
        ),
        ({"type": "string"}, 1, "The judge's answer for 'field' must be a string."),
        (
            {"type": "string", "enum": ["a", "b"]},
            "c",
            "The judge's answer for 'field' must be one of a, b.",
        ),
    ],
)
def test_a_value_that_does_not_fit_says_how(
    spec: dict[str, Any], value: Any, expected: str
) -> None:
    assert problem(spec, value) == expected


@pytest.mark.parametrize(
    ("spec", "value"),
    [
        ({"type": "boolean"}, True),
        ({"type": "number"}, 1.5),
        ({"type": "number"}, 1),
        ({"type": "integer"}, 2),
        ({"type": "integer"}, 2.0),
        ({"type": "number", "minimum": 1, "maximum": 3}, 1),
        ({"type": "number", "minimum": 1, "maximum": 3}, 3),
        ({"type": "string"}, "x"),
        ({"type": "string", "enum": ["x"]}, "x"),
        ({"type": "other"}, object()),
        ({}, object()),
    ],
)
def test_a_value_that_fits_passes(spec: dict[str, Any], value: Any) -> None:
    _check("field", spec, value)


CONFIG: dict[str, Any] = {
    "output_schema": {
        "properties": {
            "reasoning": {"type": "string"},
            "correct": {"type": "boolean"},
            "points": {"type": "number"},
            "grade": {"type": "string"},
        }
    },
    "comment_field": "reasoning",
}


def test_a_value_that_does_not_fit_is_named_by_its_property() -> None:
    answer = '{"reasoning": "r", "correct": "yes", "points": 1, "grade": "g"}'
    with pytest.raises(EvaluatorError) as raised:
        parse_answer(answer, CONFIG)
    assert raised.value.detail == "The judge's answer for 'correct' must be a boolean."


def test_properties_become_feedback_in_schema_order_with_the_comment_field_as_comment() -> None:
    answer = '{"grade": "b", "points": 2, "correct": false, "reasoning": "why"}'
    assert parse_answer(answer, CONFIG) == [
        FeedbackResult(key="correct", score=False, comment="why"),
        FeedbackResult(key="points", score=2, comment="why"),
        FeedbackResult(key="grade", value="b", comment="why"),
    ]


def test_without_a_comment_field_every_property_is_feedback() -> None:
    config = {"output_schema": {"properties": {"a": {"type": "string"}}}}
    assert parse_answer('{"a": "x"}', config) == [FeedbackResult(key="a", value="x")]


def test_invalid_json_quotes_the_answer_cut_to_a_limit() -> None:
    with pytest.raises(EvaluatorError) as raised:
        parse_answer("no" * 2000, CONFIG)
    assert raised.value.public == "the judge's answer is not valid JSON"
    assert raised.value.detail == "The judge's answer is not valid JSON: " + "no" * 999 + "n…"
    assert raised.value.__cause__ is None


def test_a_non_object_answer_is_refused_quoting_it() -> None:
    long = "[" + " " * 3000 + "]"
    with pytest.raises(EvaluatorError) as raised:
        parse_answer(long, CONFIG)
    assert raised.value.public == "the judge's answer is not a JSON object"
    assert raised.value.detail == "The judge's answer is not a JSON object: " + long[:1999] + "…"


def test_missing_and_unexpected_properties_are_named() -> None:
    with pytest.raises(EvaluatorError) as raised:
        parse_answer('{"reasoning": "r", "x": 1, "y": 2}', CONFIG)
    assert raised.value.public == "the judge's answer does not fit its output schema"
    assert raised.value.detail == (
        "The judge's answer lacks correct, points, grade and has unexpected x, y."
    )


def test_only_missing_properties_are_named() -> None:
    with pytest.raises(EvaluatorError) as raised:
        parse_answer('{"reasoning": "r", "correct": true, "points": 1}', CONFIG)
    assert raised.value.detail == "The judge's answer lacks grade."


def test_only_unexpected_properties_are_named() -> None:
    with pytest.raises(EvaluatorError) as raised:
        parse_answer(
            '{"reasoning": "r", "correct": true, "points": 1, "grade": "g", "z": 1}', CONFIG
        )
    assert raised.value.detail == "The judge's answer has unexpected z."


class LLM:
    def __init__(self, *answers: Any) -> None:
        self.answers = list(answers)
        self.calls: list[tuple[list[dict[str, Any]], dict[str, Any]]] = []

    async def chat(self, messages: list[dict[str, Any]], **options: Any) -> ChatResult:
        self.calls.append((messages, options))
        answer = self.answers.pop(0)
        if isinstance(answer, Exception):
            raise answer
        return ChatResult(content=answer, model="m", usage=Usage(), raw={})


JUDGE: dict[str, Any] = {
    "messages": [
        {"role": "system", "content": "Grade."},
        {"role": "user", "content": "Q {{inputs.q}}"},
    ],
    "output_schema": {"properties": {"ok": {"type": "boolean"}}},
}
CONTEXT = {"inputs": {"q": "2+2"}}
RENDERED = [
    {"role": "system", "content": "Grade."},
    {"role": "user", "content": "Q 2+2"},
]
STRICT = {
    "type": "object",
    "properties": {"ok": {"type": "boolean"}},
    "required": ["ok"],
    "additionalProperties": False,
}
SCHEMA_FORMAT = {
    "type": "json_schema",
    "json_schema": {"name": "evaluation", "strict": True, "schema": STRICT},
}


async def test_a_judge_sends_its_rendered_messages_with_a_strict_schema() -> None:
    llm = LLM('{"ok": true}')
    results = await run_judge({**JUDGE, "max_tokens": 33, "temperature": 0.25}, CONTEXT, llm)
    assert results == [FeedbackResult(key="ok", score=True)]
    assert llm.calls == [
        (RENDERED, {"max_tokens": 33, "temperature": 0.25, "response_format": SCHEMA_FORMAT})
    ]


async def test_a_judge_without_limits_defaults_them() -> None:
    llm = LLM('{"ok": true}')
    await run_judge(JUDGE, CONTEXT, llm)
    assert DEFAULT_MAX_TOKENS == 1024
    assert llm.calls[0][1]["max_tokens"] == 1024
    assert llm.calls[0][1]["temperature"] is None


async def test_a_zero_max_tokens_is_the_default() -> None:
    llm = LLM('{"ok": true}')
    await run_judge({**JUDGE, "max_tokens": 0}, CONTEXT, llm)
    assert llm.calls[0][1]["max_tokens"] == 1024


async def test_a_refusal_of_the_schema_falls_back_to_json_mode_once() -> None:
    llm = LLM(ProviderRefusedError("no schema"), '{"ok": false}')
    results = await run_judge({**JUDGE, "max_tokens": 9, "temperature": 0.5}, CONTEXT, llm)
    assert results == [FeedbackResult(key="ok", score=False)]
    fallback = (
        _with_instructions(RENDERED, STRICT),
        {"max_tokens": 9, "temperature": 0.5, "response_format": {"type": "json_object"}},
    )
    assert llm.calls == [
        (RENDERED, {"max_tokens": 9, "temperature": 0.5, "response_format": SCHEMA_FORMAT}),
        fallback,
    ]


async def test_a_second_refusal_in_json_mode_is_not_retried() -> None:
    llm = LLM(ProviderRefusedError("no"), ProviderRefusedError("still no"))
    with pytest.raises(ProviderRefusedError, match="still no"):
        await run_judge(JUDGE, CONTEXT, llm)
    assert len(llm.calls) == 2


async def test_json_mode_asked_for_skips_the_schema() -> None:
    llm = LLM('{"ok": true}')
    config = {**JUDGE, "response_format": "json_object", "max_tokens": 8, "temperature": 0.1}
    await run_judge(config, CONTEXT, llm)
    assert llm.calls == [
        (
            _with_instructions(RENDERED, STRICT),
            {"max_tokens": 8, "temperature": 0.1, "response_format": {"type": "json_object"}},
        )
    ]


async def test_a_judge_response_format_of_json_schema_is_the_default_path() -> None:
    llm = LLM('{"ok": true}')
    await run_judge({**JUDGE, "response_format": "json_schema"}, CONTEXT, llm)
    assert llm.calls[0][1]["response_format"] == SCHEMA_FORMAT


async def test_the_answer_content_is_parsed() -> None:
    llm = LLM(json.dumps({"ok": 3}))
    with pytest.raises(EvaluatorError):
        await run_judge(JUDGE, CONTEXT, llm)


@pytest.mark.parametrize(
    "content",
    ["[" * 100000 + "]" * 100000, '{"score": ' + "[" * 100000 + "]" * 100000 + "}"],
    ids=["bare", "inside-the-answer"],
)
def test_an_answer_nested_past_the_parsers_depth_is_an_evaluator_error(content: str) -> None:
    # Red-team RT-03 (CWE-674): a judge's answer nested deeper than the
    # parser's recursion limit failed the job as a handler error.
    with pytest.raises(EvaluatorError) as raised:
        parse_answer(content, {"output_schema": SCHEMA})
    assert raised.value.public == "the judge's answer is not valid JSON"


def test_a_judge_number_too_large_for_a_float_is_an_evaluator_error() -> None:
    # Red-team RT-04 (CWE-681): the judge's schema check raised
    # OverflowError for an integer past the float range.
    with pytest.raises(EvaluatorError) as raised:
        parse_answer('{"score": 1' + "0" * 400 + ', "note": "n"}', {"output_schema": SCHEMA})
    assert raised.value.detail == "The judge's answer for 'score' must be a number."


def test_a_judge_string_with_a_lone_surrogate_is_an_evaluator_error() -> None:
    # Red-team RT-05 (CWE-20): a judge answer escaping a lone surrogate
    # parsed into a string the worker could not send to orrery.
    with pytest.raises(EvaluatorError) as raised:
        parse_answer('{"score": 1, "note": "a\\ud800"}', {"output_schema": SCHEMA})
    assert raised.value.public == "the judge's answer is not valid JSON"
