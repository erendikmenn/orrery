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


class EvaluatorError(Exception):
    """The evaluator failed for this run; retrying will not help."""

    def __init__(self, public: str, detail: str | None = None) -> None:
        super().__init__(public)
        self.public = public
        self.detail = detail if detail is not None else public


@dataclass(frozen=True)
class FeedbackResult:
    """One feedback entry an evaluation produced."""

    key: str
    score: bool | float | int | None = None
    value: Any = None
    comment: str | None = None
    is_error: bool = False
    extra: dict[str, Any] = field(default_factory=dict)

    def preview(self) -> dict[str, Any]:
        """The ``FeedbackPreview`` of a dry run (and of the evaluator
        run's outputs): its comment cut to :data:`MAX_PREVIEW_CHARS`, and
        a value whose JSON text is longer replaced by that text, cut, so
        a job's result stays far below its 64 KiB limit."""
        value = self.value
        if value is not None:
            text = json.dumps(value, ensure_ascii=False)
            if len(text) > MAX_PREVIEW_CHARS:
                value = cut(text, MAX_PREVIEW_CHARS)
        return {
            "key": self.key,
            "score": self.score,
            "value": value,
            "comment": cut(self.comment, MAX_PREVIEW_CHARS) if self.comment else self.comment,
            "is_error": self.is_error,
        }


def cut(text: str, limit: int = MAX_COMMENT_CHARS) -> str:
    """``text`` cut to ``limit`` characters."""
    return text if len(text) <= limit else text[: limit - 1] + "…"


def errors_for(keys: list[str], error: EvaluatorError) -> list[FeedbackResult]:
    """The error feedback of ``error``: one entry per key."""
    return [FeedbackResult(key=key, comment=cut(error.detail), is_error=True) for key in keys]


def _score(value: Any, where: str) -> bool | float | int | None:
    if value is None or isinstance(value, bool):
        return value
    if isinstance(value, int | float) and math.isfinite(value):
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
    return results
