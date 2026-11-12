"""Feedback previews and code results at their limits, and how a template
reads paths: the exact messages an evaluator's author gets back."""

from __future__ import annotations

import json
from typing import Any

import pytest

from orrery_worker.evaluators.results import (
    MAX_COMMENT_CHARS,
    MAX_PREVIEW_BYTES,
    MAX_RESULTS,
    EvaluatorError,
    FeedbackResult,
    cut,
    errors_for,
    from_code,
    previews,
)
from orrery_worker.evaluators.templates import (
    ROOTS,
    TemplateError,
    Variable,
    _lookup,
    _variable,
    parse,
    render,
    text_of,
)


def test_a_detail_defaults_to_the_public_message() -> None:
    error = EvaluatorError("public")
    assert str(error) == "public"
    assert error.public == "public"
    assert error.detail == "public"
    assert EvaluatorError("public", "").detail == ""
    assert EvaluatorError("public", "private").detail == "private"


def test_a_feedback_result_defaults_to_empty() -> None:
    result = FeedbackResult(key="k")
    assert (result.score, result.value, result.comment, result.is_error) == (
        None,
        None,
        None,
        False,
    )
    assert result.extra == {}


def test_a_preview_keeps_short_values_as_they_are() -> None:
    assert FeedbackResult(key="k", score=1, value=[1], comment="c", is_error=True).preview(10) == {
        "key": "k",
        "score": 1,
        "value": [1],
        "comment": "c",
        "is_error": True,
    }


def test_a_preview_keeps_absent_text_absent() -> None:
    assert FeedbackResult(key="k", comment="").preview(10) == {
        "key": "k",
        "score": None,
        "value": None,
        "comment": "",
        "is_error": False,
    }


def test_a_preview_cuts_long_values_as_json_text() -> None:
    preview = FeedbackResult(key="k", value={"a": "x" * 50}).preview(10)
    assert preview["value"] == '{"a": "xx…'


def test_a_preview_measures_values_in_characters() -> None:
    assert FeedbackResult(key="k", value="é" * 8).preview(10)["value"] == "é" * 8
    assert FeedbackResult(key="k", value="é" * 9).preview(10)["value"] == '"' + "é" * 8 + "…"


def test_a_preview_at_exactly_its_limit_is_kept() -> None:
    assert FeedbackResult(key="k", value="abc").preview(5)["value"] == "abc"


def test_a_preview_cuts_long_comments() -> None:
    assert FeedbackResult(key="k", comment="x" * 11).preview(10)["comment"] == "x" * 9 + "…"
    assert FeedbackResult(key="k", comment="x" * 10).preview(10)["comment"] == "x" * 10


def test_the_default_preview_limit_is_1500() -> None:
    preview = FeedbackResult(key="k", comment="x" * 2000).preview()
    assert len(preview["comment"]) == 1500


def test_previews_that_fit_are_not_shrunk() -> None:
    results = [FeedbackResult(key=str(i), comment="x" * 1000) for i in range(3)]
    assert previews(results) == [result.preview() for result in results]


def preview_bytes(values: list[dict[str, Any]]) -> int:
    return len(json.dumps(values, ensure_ascii=True).encode("ascii"))


def test_previews_shrink_by_halving_until_they_fit() -> None:
    results = [FeedbackResult(key=str(i), comment="😀" * 1500) for i in range(20)]
    values = previews(results)
    # 20 comments of n characters take 20 * 12 * n bytes escaped.
    assert all(value["comment"] == "😀" * 186 + "…" for value in values)
    assert preview_bytes(values) <= MAX_PREVIEW_BYTES


def row_bytes() -> int:
    return preview_bytes([FeedbackResult(key="k").preview()])


def test_previews_exactly_at_the_budget_fit() -> None:
    padding = MAX_PREVIEW_BYTES - row_bytes()
    result = FeedbackResult(key="k" + "x" * padding)
    assert preview_bytes([result.preview()]) == MAX_PREVIEW_BYTES
    assert previews([result]) == [result.preview()]


def test_keys_alone_over_the_budget_cannot_be_previewed() -> None:
    too_big = [FeedbackResult(key="k" * (MAX_PREVIEW_BYTES + 1))]
    with pytest.raises(EvaluatorError) as raised:
        previews(too_big)
    assert raised.value.public == "evaluator result metadata exceeds the preview byte limit"
    assert raised.value.detail == raised.value.public


def test_previews_shrink_all_the_way_to_a_limit_of_zero() -> None:
    # A one-character comment always fits a limit of 1 as "…": six escaped
    # bytes; at limit 0 it is empty. So enough rows fit only at limit 0.
    empty_row = preview_bytes([FeedbackResult(key="k", comment="").preview()])
    per_row = empty_row + 2  # the ", " between rows
    rows = (MAX_PREVIEW_BYTES + 2) // per_row
    results = [FeedbackResult(key="k", comment="😀😀") for _ in range(rows)]
    assert preview_bytes([r.preview(1) for r in results]) > MAX_PREVIEW_BYTES
    assert preview_bytes([r.preview(0) for r in results]) <= MAX_PREVIEW_BYTES
    assert all(value["comment"] == "" for value in previews(results))


@pytest.mark.parametrize(
    ("text", "limit", "expected"),
    [
        ("abc", 0, ""),
        ("abc", -1, ""),
        ("abc", 1, "…"),
        ("abc", 2, "a…"),
        ("abc", 3, "abc"),
        ("abc", 4, "abc"),
    ],
)
def test_cut_keeps_within_its_limit(text: str, limit: int, expected: str) -> None:
    assert cut(text, limit) == expected


def test_cut_defaults_to_the_comment_limit() -> None:
    assert cut("x" * 8001) == "x" * 7999 + "…"
    assert cut("x" * 8000) == "x" * 8000
    assert MAX_COMMENT_CHARS == 8000


def test_errors_are_one_feedback_per_key_with_the_cut_detail() -> None:
    error = EvaluatorError("public", "d" * 9000)
    assert errors_for(["a", "b"], error) == [
        FeedbackResult(key="a", comment="d" * 7999 + "…", is_error=True),
        FeedbackResult(key="b", comment="d" * 7999 + "…", is_error=True),
    ]


def evaluator_error(result: Any, keys: list[str] | None = None) -> EvaluatorError:
    with pytest.raises(EvaluatorError) as raised:
        from_code(result, keys or ["k"])
    return raised.value


@pytest.mark.parametrize(
    ("result", "keys", "public", "detail"),
    [
        (
            {"results": "x"},
            None,
            "the code evaluator's results are not a list",
            "evaluate() returned {'results': ...} whose value is not a list.",
        ),
        (
            {"results": []},
            None,
            "the code evaluator returned no result or more than 20",
            "evaluate() must return 1 to 20 results.",
        ),
        (
            {"results": [{"key": "k"}] * 21},
            None,
            "the code evaluator returned no result or more than 20",
            "evaluate() must return 1 to 20 results.",
        ),
        (
            7,
            None,
            "the code evaluator returned a result that is not a dict",
            "evaluate() must return a dict; result 1 is a int.",
        ),
        (
            {"results": [{"key": "k"}, "x"]},
            ["k"],
            "the code evaluator returned a result that is not a dict",
            "evaluate() must return a dict; result 2 is a str.",
        ),
        (
            {"key": "k", "b": 1, "a": 2},
            None,
            "the code evaluator returned a result with unknown fields",
            "result 1 has unknown fields: a, b.",
        ),
        (
            {"key": "z"},
            ["k", "l"],
            "the code evaluator returned a key it does not declare",
            "result 1 names key 'z'; the evaluator declares k, l.",
        ),
        (
            {"score": 1},
            ["k", "l"],
            "the code evaluator returned a key it does not declare",
            "result 1 names key None; the evaluator declares k, l.",
        ),
        (
            {"key": 5},
            None,
            "the code evaluator returned a key it does not declare",
            "result 1 names key 5; the evaluator declares k.",
        ),
        (
            {"results": [{"key": "k"}, {"key": "k"}]},
            ["k"],
            "the code evaluator returned a key twice",
            "evaluate() returned key 'k' twice.",
        ),
        (
            {"key": "k", "comment": 5},
            None,
            "the code evaluator returned a comment that is not a string",
            "The comment of result 1 must be a string.",
        ),
        (
            {"key": "k", "score": "x"},
            None,
            "the code evaluator's result 1 score is not a number or a boolean",
            "The result 1 score must be a number or a boolean, not str.",
        ),
        (
            {"key": "k", "score": float("nan")},
            None,
            "the code evaluator's result 1 score is not a number or a boolean",
            "The result 1 score must be a number or a boolean, not float.",
        ),
        (
            {"key": "k", "score": float("inf")},
            None,
            "the code evaluator's result 1 score is not a number or a boolean",
            "The result 1 score must be a number or a boolean, not float.",
        ),
    ],
    ids=[
        "results-not-list",
        "empty",
        "too-many",
        "not-a-dict",
        "second-not-a-dict",
        "unknown-fields",
        "undeclared-key",
        "no-key-many-declared",
        "non-string-key",
        "duplicate",
        "comment-not-string",
        "score-string",
        "score-nan",
        "score-inf",
    ],
)
def test_a_code_result_that_does_not_fit_says_exactly_why(
    result: Any, keys: list[str] | None, public: str, detail: str
) -> None:
    error = evaluator_error(result, keys)
    assert error.public == public
    assert error.detail == detail


def test_the_limit_of_results_is_twenty() -> None:
    assert MAX_RESULTS == 20
    keys = [f"k{i}" for i in range(20)]
    results = from_code({"results": [{"key": key} for key in keys]}, keys)
    assert [r.key for r in results] == keys


def test_a_lone_declared_key_may_be_left_out() -> None:
    assert from_code({"score": 1, "value": "v", "comment": "c"}, ["k"]) == [
        FeedbackResult(key="k", score=1, value="v", comment="c")
    ]


def test_a_lone_result_may_be_returned_without_a_list() -> None:
    assert from_code({"key": "k"}, ["k"]) == [FeedbackResult(key="k")]


def test_a_results_key_means_a_list_of_results_even_with_one_key() -> None:
    assert from_code({"results": [{"score": True}]}, ["k"]) == [FeedbackResult(key="k", score=True)]


def test_a_code_comment_is_cut_to_the_limit() -> None:
    [result] = from_code({"comment": "c" * 8001}, ["k"])
    assert result.comment == "c" * 7999 + "…"


def test_scores_may_be_null_booleans_or_finite_numbers() -> None:
    for score in (None, True, False, 0, 1.5):
        [result] = from_code({"score": score}, ["k"])
        assert result.score == score


def test_a_variable_renders_as_its_dotted_path() -> None:
    assert str(Variable("inputs", ("a", "b"))) == "inputs.a.b"
    assert str(Variable("metadata", ())) == "metadata"


@pytest.mark.parametrize(
    ("tag", "expected"),
    [
        ("inputs", Variable("inputs", ())),
        (" outputs.a.b ", Variable("outputs", ("a", "b"))),
        ("reference_outputs.x", Variable("reference_outputs", ("x",))),
        ("metadata.0", Variable("metadata", ("0",))),
    ],
)
def test_a_tag_is_a_root_and_keys(tag: str, expected: Variable) -> None:
    assert _variable(tag) == expected


def test_the_roots_are_the_four_documented_ones() -> None:
    assert ROOTS == ("inputs", "outputs", "reference_outputs", "metadata")


@pytest.mark.parametrize(
    ("tag", "message"),
    [
        ("   ", "an empty {{ }} variable"),
        ("in puts", "a {{ }} variable that is not a path"),
        ("inputs\tq", "a {{ }} variable that is not a path"),
        ("in{x", "a {{ }} variable that is not a path"),
        ("in}x", "a {{ }} variable that is not a path"),
        ("runs.q", "a {{ }} variable with an unknown root"),
        ("inputs..q", "a {{ }} variable with an empty key"),
        ("inputs.q.", "a {{ }} variable with an empty key"),
    ],
)
def test_a_bad_tag_says_what_is_wrong(tag: str, message: str) -> None:
    with pytest.raises(TemplateError) as raised:
        _variable(tag)
    assert str(raised.value) == message


def test_a_template_parses_into_text_and_variables() -> None:
    assert parse("a{{inputs.q}}b{{ outputs }}") == [
        "a",
        Variable("inputs", ("q",)),
        "b",
        Variable("outputs", ()),
    ]


def test_a_template_of_only_a_variable_has_no_text_pieces() -> None:
    assert parse("{{inputs}}") == [Variable("inputs", ())]


def test_an_empty_template_has_no_pieces() -> None:
    assert parse("") == []


def test_an_unclosed_tag_is_refused() -> None:
    with pytest.raises(TemplateError) as raised:
        parse("a {{ inputs")
    assert str(raised.value) == "a {{ without a closing }}"


MISSING = object()


@pytest.mark.parametrize(
    ("value", "keys", "expected"),
    [
        ({"a": {"b": 1}}, ("a", "b"), 1),
        ({"a": None}, ("a",), None),
        ([10, 20], ("1",), 20),
        ([10, 20], ("01",), 20),
        ([10], ("0",), 10),
        (list(range(11)), ("10",), 10),
    ],
)
def test_a_path_finds_its_value(value: Any, keys: tuple[str, ...], expected: Any) -> None:
    assert _lookup(value, keys) == expected


@pytest.mark.parametrize(
    ("value", "keys"),
    [
        ({"a": 1}, ("b",)),
        ({"a": 1}, ("a", "b")),
        ([1], ("1",)),
        ([1], ("x",)),
        ([1], ("\u0661",)),
        ([1], ("1" + "0" * 20,)),
        ("text", ("0",)),
    ],
)
def test_a_path_without_a_value_is_missing(value: Any, keys: tuple[str, ...]) -> None:
    from orrery_worker.evaluators import templates

    assert _lookup(value, keys) is templates._MISSING


def test_leading_zeros_do_not_count_as_digits() -> None:
    from orrery_worker.evaluators import templates

    assert _lookup([1], ("0" * 25,)) == 1
    assert _lookup([1, 2], ("0" * 19 + "1",)) == 2
    # Twenty significant digits index past any list, but are not refused early.
    assert _lookup([1], ("1" + "0" * 19,)) is templates._MISSING


def test_text_of_inserts_strings_raw_and_the_rest_as_compact_json() -> None:
    assert text_of("x y") == "x y"
    assert text_of({"a": [1, 2], "é": None}) == '{"a":[1,2],"é":null}'
    assert text_of(True) == "true"


def test_rendering_replaces_variables_and_leaves_values_alone() -> None:
    assert render(
        "{{inputs.a}}-{{outputs}}", {"inputs": {"a": "{{inputs.b}}"}, "outputs": [1]}
    ) == ("{{inputs.b}}-[1]")


def test_a_bad_template_is_an_evaluator_error_with_the_reason() -> None:
    with pytest.raises(EvaluatorError) as raised:
        render("{{nope}}", {})
    assert raised.value.public == "the evaluator's prompt template is invalid"
    assert raised.value.detail == "Invalid template: a {{ }} variable with an unknown root."
    assert raised.value.__cause__ is None


@pytest.mark.parametrize(
    ("template", "context"),
    [("{{inputs.q}}", {"inputs": {}}), ("{{outputs}}", {"inputs": {}})],
    ids=["no-key", "no-root"],
)
def test_a_missing_value_is_an_evaluator_error_naming_the_variable(
    template: str, context: dict[str, Any]
) -> None:
    with pytest.raises(EvaluatorError) as raised:
        render(template, context)
    variable = template.strip("{}")
    assert raised.value.public == "a template variable has no value for this run"
    assert raised.value.detail == (
        f"The template variable {{{{{variable}}}}} has no value for this run."
    )


def test_a_rendered_prompt_may_use_exactly_its_budget() -> None:
    assert render("é{{inputs}}", {"inputs": "abc"}, max_bytes=5) == "éabc"


@pytest.mark.parametrize(
    ("template", "context", "limit"),
    [("abc", {}, 2), ("{{inputs}}", {"inputs": "é"}, 1), ("é{{inputs}}", {"inputs": "é"}, 3)],
    ids=["text", "value", "multibyte"],
)
def test_a_rendered_prompt_past_its_budget_is_refused(
    template: str, context: dict[str, Any], limit: int
) -> None:
    with pytest.raises(EvaluatorError) as raised:
        render(template, context, max_bytes=limit)
    assert raised.value.public == "the rendered prompt is too large"
    assert raised.value.detail == "The rendered prompt exceeds its byte limit."


def test_a_template_counts_against_a_four_mebibyte_default_budget() -> None:
    limit = 4 * 1024 * 1024
    assert len(render("x" * limit, {})) == limit
    with pytest.raises(EvaluatorError):
        render("x" * (limit + 1), {})


@pytest.mark.parametrize("score", [10**400, -(10**400)], ids=["positive", "negative"])
def test_a_score_too_large_for_a_float_is_an_evaluator_error(score: int) -> None:
    # Red-team RT-04 (CWE-681): math.isfinite raised OverflowError for an
    # integer past the float range, which failed the job as a handler error
    # (retried, no error feedback) instead of an evaluator error.
    error = evaluator_error({"key": "k", "score": score}, None)
    assert error.public == "the code evaluator's result 1 score is not a number or a boolean"
    assert from_code({"key": "k", "score": 10**300}, ["k"])[0].score == 10**300


@pytest.mark.parametrize(
    "result",
    [
        {"key": "k", "score": 1, "comment": "a\ud800b"},
        {"key": "k", "value": {"text": "a\udfff"}},
        {"key": "k", "value": [1, float("nan")]},
        {"key": "k", "value": {"x": float("-inf")}},
    ],
    ids=["comment-lone-surrogate", "value-lone-surrogate", "value-nan", "value-infinity"],
)
def test_a_result_that_cannot_travel_as_json_is_an_evaluator_error(result: Any) -> None:
    # Red-team RT-05 (CWE-20): the worker sent these to orrery as they
    # were; encoding them raised UnicodeEncodeError or ValueError, which
    # failed the job as a handler error (retried, no error feedback).
    error = evaluator_error(result)
    assert error.public == "the code evaluator's result is not JSON"
    assert error.detail.startswith("Result 1 cannot be sent as JSON")


def test_an_evaluator_error_carries_no_lone_surrogate() -> None:
    # Red-team RT-05 (CWE-20): an exception message or a forged failure
    # report with a lone surrogate became an error comment and last_error
    # that could not be sent to orrery.
    error = EvaluatorError("raised a\ud800", "Traceback: b\udfff")
    assert (error.public, error.detail) == ("raised a?", "Traceback: b?")
    assert json.dumps([error.public, error.detail], ensure_ascii=False).encode("utf-8")
    assert errors_for(["k"], error)[0].comment == "Traceback: b?"
