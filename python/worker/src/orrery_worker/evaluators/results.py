"""What an evaluation produces: feedback results, or an evaluator error.

An :class:`EvaluatorError` is a problem with the evaluator or its answer
for this run (a template value that is missing, an answer that is not
valid JSON or does not fit the schema, a code evaluator that raised or
timed out). It becomes error feedback and fails the job without a retry.
It has two messages: ``public``, kept as the job's ``last_error`` (never
run content), and ``detail``, the feedback comment (which may quote the
answer or a traceback: feedback belongs to the workspace).
"""

from __future__ import annotations

import json
import math
from dataclasses import dataclass, field
from typing import Any

#: The most results one evaluation returns.
MAX_RESULTS = 20
#: The longest comment kept.
MAX_COMMENT_CHARS = 8_000
#: The longest comment and value text of a preview.
MAX_PREVIEW_CHARS = 1_500
#: Aggregate preview budget; leaves room for completion metadata below 64 KiB.
MAX_PREVIEW_BYTES = 48 * 1024


class EvaluatorError(Exception):
    """The evaluator failed for this run; retrying will not help."""

    def __init__(self, public: str, detail: str | None = None) -> None:
        public = utf8(public)
        super().__init__(public)
        self.public = public
        self.detail = utf8(detail) if detail is not None else public


def utf8(text: str) -> str:
    """``text`` without lone surrogates (each becomes ``?``): a message
    quoting an answer or a traceback must still travel to orrery as JSON
    (CWE-20)."""
    try:
        text.encode("utf-8")
    except UnicodeEncodeError:
        return text.encode("utf-8", "replace").decode("utf-8")
    return text


def sendable(results: list[FeedbackResult], public: str) -> list[FeedbackResult]:
    """``results``, unless a value or comment cannot travel to orrery as
    JSON (NaN or an infinity inside a value, a lone surrogate in a
    string): then the evaluator error ``public`` (CWE-20)."""
    for index, result in enumerate(results, 1):
        try:
            json.dumps([result.value, result.comment], ensure_ascii=False, allow_nan=False).encode(
                "utf-8"
            )
        except (ValueError, RecursionError) as error:
            raise EvaluatorError(
                public,
                f"Result {index} cannot be sent as JSON ({type(error).__name__}): "
                "NaN, an infinity or a lone surrogate.",
            ) from None
    return results


@dataclass(frozen=True)
class FeedbackResult:
    """One feedback entry an evaluation produced."""

    key: str
    score: bool | float | int | None = None
    value: Any = None
    comment: str | None = None
    is_error: bool = False
    extra: dict[str, Any] = field(default_factory=dict)

    def preview(self, max_chars: int = MAX_PREVIEW_CHARS) -> dict[str, Any]:
        """One preview with bounded text. Use :func:`previews` to also bound
        the aggregate serialized byte size of an evaluation's results."""
        value = self.value
        if value is not None:
            text = json.dumps(value, ensure_ascii=False)
            if len(text) > max_chars:
                value = cut(text, max_chars)
        return {
            "key": self.key,
            "score": self.score,
            "value": value,
            "comment": cut(self.comment, max_chars) if self.comment else self.comment,
            "is_error": self.is_error,
        }


def previews(results: list[FeedbackResult]) -> list[dict[str, Any]]:
    """Keep every key and score while shrinking text to an aggregate byte
    budget. ASCII escaping is conservative for both JSON encoders used by
    clients: Unicode, quotes and control characters all count in the limit."""
    limit = MAX_PREVIEW_CHARS
    while True:
        values = [result.preview(limit) for result in results]
        if len(json.dumps(values, ensure_ascii=True).encode("ascii")) <= MAX_PREVIEW_BYTES:
            return values
        if limit == 0:
            raise EvaluatorError("evaluator result metadata exceeds the preview byte limit")
        limit //= 2


def cut(text: str, limit: int = MAX_COMMENT_CHARS) -> str:
    """``text`` cut to ``limit`` characters."""
    if limit <= 0:
        return ""
    return text if len(text) <= limit else text[: limit - 1] + "…"


def errors_for(keys: list[str], error: EvaluatorError) -> list[FeedbackResult]:
    """The error feedback of ``error``: one entry per key."""
    return [FeedbackResult(key=key, comment=cut(error.detail), is_error=True) for key in keys]


def finite(value: int | float) -> bool:
    """Whether ``value`` is a finite float, as orrery stores scores. An
    integer too large for a float is not (``math.isfinite`` raises
    OverflowError for it, CWE-681)."""
    try:
        return math.isfinite(value)
    except OverflowError:
        return False


def _score(value: Any, where: str) -> bool | float | int | None:
    if value is None or isinstance(value, bool):
        return value
    if isinstance(value, int | float) and finite(value):
        return value
    raise EvaluatorError(
        f"the code evaluator's {where} score is not a number or a boolean",
        f"The {where} score must be a number or a boolean, not {type(value).__name__}.",
    )


def from_code(result: Any, feedback_keys: list[str]) -> list[FeedbackResult]:
    """The feedback of a code evaluator's return value:
    ``{"key", "score", "value", "comment"}`` or ``{"results": [...]}`` of
    those, keys among ``feedback_keys`` (a lone key may be left out)."""
    if isinstance(result, dict) and "results" in result:
        items = result["results"]
        if not isinstance(items, list):
            raise EvaluatorError(
                "the code evaluator's results are not a list",
                "evaluate() returned {'results': ...} whose value is not a list.",
            )
    else:
        items = [result]
    if not items or len(items) > MAX_RESULTS:
        raise EvaluatorError(
            f"the code evaluator returned no result or more than {MAX_RESULTS}",
            f"evaluate() must return 1 to {MAX_RESULTS} results.",
        )
    results: list[FeedbackResult] = []
    for index, item in enumerate(items):
        where = f"result {index + 1}"
        if not isinstance(item, dict):
            raise EvaluatorError(
                "the code evaluator returned a result that is not a dict",
                f"evaluate() must return a dict; {where} is a {type(item).__name__}.",
            )
        unknown = set(item) - {"key", "score", "value", "comment"}
        if unknown:
            raise EvaluatorError(
                "the code evaluator returned a result with unknown fields",
                f"{where} has unknown fields: {', '.join(sorted(map(str, unknown)))}.",
            )
        key = item.get("key")
        if key is None and len(feedback_keys) == 1:
            key = feedback_keys[0]
        if not isinstance(key, str) or key not in feedback_keys:
            raise EvaluatorError(
                "the code evaluator returned a key it does not declare",
                f"{where} names key {key!r}; the evaluator declares {', '.join(feedback_keys)}.",
            )
        if any(r.key == key for r in results):
            raise EvaluatorError(
                "the code evaluator returned a key twice",
                f"evaluate() returned key {key!r} twice.",
            )
        comment = item.get("comment")
        if comment is not None and not isinstance(comment, str):
            raise EvaluatorError(
                "the code evaluator returned a comment that is not a string",
                f"The comment of {where} must be a string.",
            )
        results.append(
            FeedbackResult(
                key=key,
                score=_score(item.get("score"), where),
                value=item.get("value"),
                comment=cut(comment) if comment is not None else None,
            )
        )
    return sendable(results, "the code evaluator's result is not JSON")
