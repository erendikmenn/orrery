"""Iterative JSON handling: the 1,000-level contract must not depend on Python's stack."""

import json
import math
import re
from dataclasses import dataclass
from decimal import Decimal
from typing import Literal, cast

type Json = bool | int | float | Decimal | str | list[Json] | dict[str, Json] | None
_NUMBER = re.compile(r"-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?")
_DECODER = json.JSONDecoder()


@dataclass(frozen=True)
class CanonicalPolicy:
    """D1/G1 structural canonicalization with exact wire number spelling.

    Spec: data-model.md#41-fields
    """

    sort_keys: bool = True
    numbers: Literal["preserve", "normalize"] = "preserve"
    duplicate_keys: Literal["last", "reject"] = "last"
    max_depth: int = 1000


class _IntegerLexeme(int):
    lexeme: str

    def __new__(cls, token: str) -> "_IntegerLexeme":
        value = super().__new__(cls, token)
        value.lexeme = token
        return value


class _DecimalLexeme(Decimal):
    lexeme: str

    def __new__(cls, token: str) -> "_DecimalLexeme":
        value = super().__new__(cls, token)
        value.lexeme = token
        return value


DEFAULT_POLICY = CanonicalPolicy()


def clean_text(value: str, *, nul: Literal["keep", "replace", "reject"] = "keep") -> str:
    """Spec: langsmith-compat.md#25-validation-and-json-decoding"""
    # UTF-16 pairs form a scalar; unpaired code units become U+FFFD.
    value = value.encode("utf-16-le", "surrogatepass").decode("utf-16-le", "replace")
    if nul == "reject" and "\0" in value:
        raise ValueError("NUL is forbidden in names")
    return value.replace("\0", "\ufffd") if nul == "replace" else value


def loads(data: bytes | str, policy: CanonicalPolicy = DEFAULT_POLICY) -> Json:
    """Decode lenient Unicode, but strict JSON grammar, without recursive containers.

    Spec: langsmith-compat.md#25-validation-and-json-decoding
    """
    text = data.decode("utf-8", "replace") if isinstance(data, bytes) else data
    # Frames: container, state, pending object key. Scalars use stdlib only for strings.
    frames: list[tuple[list[Json] | dict[str, Json], str, str]] = []
    position = 0
    result: Json = None
    have_root = False
    while True:
        while position < len(text) and text[position] in " \t\r\n":
            position += 1
        if have_root and not frames:
            if position != len(text):
                raise ValueError("trailing JSON data")
            return result
        if position == len(text):
            raise ValueError("incomplete JSON")
        char = text[position]
        if frames:
            container, state, key = frames[-1]
            close = "]" if isinstance(container, list) else "}"
            if state in ("first", "after") and char == close:
                frames.pop()
                position += 1
                continue
            if state == "after":
                if char != ",":
                    raise ValueError("expected JSON comma")
                frames[-1] = (container, "next", "")
                position += 1
                continue
            if isinstance(container, dict) and state in ("first", "next"):
                if char != '"':
                    raise ValueError("expected JSON object key")
                raw_key, position = _DECODER.raw_decode(text, position)
                key = clean_text(cast(str, raw_key))
                if key in container and policy.duplicate_keys == "reject":
                    raise ValueError("duplicate JSON key")
                frames[-1] = (container, "colon", key)
                continue
            if state == "colon":
                if char != ":":
                    raise ValueError("expected JSON colon")
                frames[-1] = (container, "value", key)
                position += 1
                continue
        value: Json
        if char in "[{":
            value = [] if char == "[" else {}
            position += 1
        elif char == '"':
            raw, position = _DECODER.raw_decode(text, position)
            value = clean_text(cast(str, raw))
        elif text.startswith("true", position):
            value, position = True, position + 4
        elif text.startswith("false", position):
            value, position = False, position + 5
        elif text.startswith("null", position):
            value, position = None, position + 4
        else:
            match = _NUMBER.match(text, position)
            if match is None:
                raise ValueError("invalid JSON value")
            token = match.group()
            value = (
                _DecimalLexeme(token) if any(c in token for c in ".eE") else _IntegerLexeme(token)
            )
            position = match.end()
        if frames:
            container, _, key = frames[-1]
            if isinstance(container, list):
                container.append(value)
            else:
                container[key] = value
            frames[-1] = (container, "after", "")
        else:
            result, have_root = value, True
        if isinstance(value, list | dict):
            if len(frames) >= policy.max_depth:
                raise ValueError("json_too_deep")
            frames.append((value, "first", ""))


def dumps(
    value: Json,
    policy: CanonicalPolicy = DEFAULT_POLICY,
    *,
    nul: Literal["keep", "replace", "reject"] = "keep",
) -> str:
    """Serialize compact UTF-8 text; object order and number spelling follow G1 policy.

    Spec: data-model.md#41-fields
    Spec: langsmith-compat.md#25-validation-and-json-decoding
    """
    output: list[str] = []
    pending: list[tuple[Json, int, bool]] = [(value, 0, False)]
    while pending:
        item, depth, literal = pending.pop()
        if literal:
            output.append(cast(str, item))
        elif isinstance(item, list | dict):
            if depth >= policy.max_depth:
                raise ValueError("json_too_deep")
            tokens: list[Json] = []
            if isinstance(item, dict):
                # Normalization may collapse distinct surrogate spellings into one key.
                normalized: dict[str, Json] = {}
                for key, child in item.items():
                    key = clean_text(key, nul=nul)
                    if key in normalized and policy.duplicate_keys == "reject":
                        raise ValueError("duplicate JSON key")
                    normalized[key] = child
                keys = sorted(normalized) if policy.sort_keys else list(normalized)
                output.append("{")
                pending.append(("}", depth, True))
                for index, key in reversed(list(enumerate(keys))):
                    if index < len(keys) - 1:
                        pending.append((",", depth, True))
                    pending.append((normalized[key], depth + 1, False))
                    pending.append((":", depth, True))
                    pending.append((json.dumps(key, ensure_ascii=False), depth, True))
            else:
                tokens = item
                output.append("[")
                pending.append(("]", depth, True))
                for index in range(len(tokens) - 1, -1, -1):
                    if index < len(tokens) - 1:
                        pending.append((",", depth, True))
                    pending.append((tokens[index], depth + 1, False))
        elif isinstance(item, str):
            output.append(json.dumps(clean_text(item, nul=nul), ensure_ascii=False))
        elif item is None:
            output.append("null")
        elif isinstance(item, bool):
            output.append("true" if item else "false")
        elif isinstance(item, _IntegerLexeme | _DecimalLexeme) and policy.numbers == "preserve":
            output.append(item.lexeme)
        elif isinstance(item, Decimal | float):
            number = Decimal(str(item)) if isinstance(item, float) else item
            if not number.is_finite() or (isinstance(item, float) and not math.isfinite(item)):
                raise ValueError("non-finite JSON number")
            if policy.numbers == "normalize":
                # Do not use Decimal.normalize(): it rounds under the ambient context.
                sign, digits, exponent = number.as_tuple()
                if not any(digits):
                    output.append("0")
                    continue
                assert isinstance(exponent, int)
                while len(digits) > 1 and digits[-1] == 0:
                    digits, exponent = digits[:-1], exponent + 1
                number = Decimal((sign, digits, exponent))
            output.append(str(number).lower())
        else:
            output.append(str(item))
    return "".join(output)


def canonical_bytes(value: Json, policy: CanonicalPolicy = DEFAULT_POLICY) -> bytes:
    """Spec: data-model.md#41-fields"""
    return dumps(value, policy).encode("utf-8")
