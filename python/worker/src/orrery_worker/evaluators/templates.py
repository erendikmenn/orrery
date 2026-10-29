"""A judge's prompt templates (ADR 0016; the grammar orrery-core checks
when an evaluator is written, ``crates/orrery-core/src/evaluator/template.rs``).

A template is text with ``{{ path }}`` variables: a root (``inputs``,
``outputs``, ``reference_outputs``, ``metadata``) and ``.``-separated keys
(a key of digits also indexes an array). A string value is inserted as
it is, any other as compact JSON; a path without a value is an evaluator
error. Values are not templates themselves: a value holding ``{{ x }}``
is inserted as text. Both implementations follow
``docs/contracts/evaluator-templates.json``.
"""

from __future__ import annotations

import json
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any

from orrery_worker.evaluators.results import EvaluatorError

ROOTS = ("inputs", "outputs", "reference_outputs", "metadata")


class TemplateError(ValueError):
    """A template orrery would have refused (it checks them on write)."""


@dataclass(frozen=True)
class Variable:
    """A ``{{ path }}`` variable."""

    root: str
    keys: tuple[str, ...]

    def __str__(self) -> str:
        return ".".join((self.root, *self.keys))


Piece = str | Variable


def _variable(tag: str) -> Variable:
    path = tag.strip()
    if not path:
        raise TemplateError("an empty {{ }} variable")
    if any(c.isspace() or c in "{}" for c in path):
        raise TemplateError("a {{ }} variable that is not a path")
    root, *keys = path.split(".")
    if root not in ROOTS:
        raise TemplateError("a {{ }} variable with an unknown root")
    if any(not key for key in keys):
        raise TemplateError("a {{ }} variable with an empty key")
    return Variable(root, tuple(keys))


def parse(template: str) -> list[Piece]:
    """``template`` as text and variables."""
    pieces: list[Piece] = []
    rest = template
    while (start := rest.find("{{")) != -1:
        if start:
            pieces.append(rest[:start])
        tag = rest[start + 2 :]
        end = tag.find("}}")
        if end == -1:
            raise TemplateError("a {{ without a closing }}")
        pieces.append(_variable(tag[:end]))
        rest = tag[end + 2 :]
    if rest:
        pieces.append(rest)
    return pieces


_MISSING = object()


def _lookup(value: Any, keys: tuple[str, ...]) -> Any:
    for key in keys:
        if isinstance(value, Mapping):
            value = value.get(key, _MISSING)
        elif isinstance(value, list) and key.isascii() and key.isdigit():
            digits = key.lstrip("0") or "0"
            if len(digits) > 20:
                return _MISSING
            index = int(digits)
            value = value[index] if index < len(value) else _MISSING
        else:
            return _MISSING
        if value is _MISSING:
            return _MISSING
    return value


def text_of(value: Any) -> str:
    """A value as a template inserts it: a string as it is, anything else
    as compact JSON."""
    if isinstance(value, str):
        return value
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def render(template: str, context: Mapping[str, Any], *, max_bytes: int = 4 * 1024 * 1024) -> str:
    """``template`` with its variables replaced by their values in
    ``context`` (a root absent from it has no value)."""
    try:
        pieces = parse(template)
    except TemplateError as error:
        raise EvaluatorError(
            "the evaluator's prompt template is invalid", f"Invalid template: {error}."
        ) from None
    out: list[str] = []
    remaining = max_bytes
    for piece in pieces:
        if isinstance(piece, str):
            text = piece
        else:
            value = _lookup(context[piece.root], piece.keys) if piece.root in context else _MISSING
            if value is _MISSING:
                raise EvaluatorError(
                    "a template variable has no value for this run",
                    f"The template variable {{{{{piece}}}}} has no value for this run.",
                )
            text = text_of(value)
        remaining -= len(text.encode("utf-8"))
        if remaining < 0:
            raise EvaluatorError(
                "the rendered prompt is too large", "The rendered prompt exceeds its byte limit."
            )
        out.append(text)
    return "".join(out)
