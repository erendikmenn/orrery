"""JSON as the record holds it, and Python values as the agent expects them."""

from __future__ import annotations

import inspect
import json
import typing
from collections.abc import Callable, Mapping
from typing import Any

import pydantic
from langsmith._internal._serde import dumps_json

from ._errors import CannotGiveBack

_SHOWN = 80


def as_json(value: Any) -> Any:
    """``value`` as the SDK would send it: its own encoder, so both sides agree."""
    return json.loads(dumps_json(value))


def key(value: Any) -> str:
    """Equal for equal JSON, whatever the order of its keys."""
    return json.dumps(value, sort_keys=True)


def difference(recorded: Any, now: Any, path: str = "") -> str | None:
    """Where two JSON values first differ, for a reader."""
    if key(recorded) == key(now):
        return None
    if isinstance(recorded, dict) and isinstance(now, dict):
        for name in sorted(recorded.keys() | now.keys()):
            here = f"{path}.{name}" if path else name
            if name not in now:
                return f"{here} is gone"
            if name not in recorded:
                return f"{here} is new"
            if found := difference(recorded[name], now[name], here):
                return found
    if isinstance(recorded, list) and isinstance(now, list):
        for index, (was, is_now) in enumerate(zip(recorded, now, strict=False)):
            if found := difference(was, is_now, f"{path}[{index}]"):
                return found
        return f"{path or 'the list'} has {len(now)} items, not {len(recorded)}"
    return f"{path or 'the value'} was {_short(recorded)}, now {_short(now)}"


def _short(value: Any) -> str:
    text = json.dumps(value, ensure_ascii=False)
    return printable(text if len(text) <= _SHOWN else text[: _SHOWN - 1] + "…")


def printable(text: str) -> str:
    """``text`` without the characters that could redraw a terminal."""
    return "".join(c if c.isprintable() or c == "\n" else f"\\u{ord(c):04x}" for c in text)


def without_usage(outputs: dict[str, Any]) -> dict[str, Any]:
    """An answer that cost nothing this time, as the new trace shows it."""
    shown = {name: value for name, value in outputs.items() if name != "usage_metadata"}
    legacy = shown.get("llm_output")
    if isinstance(legacy, dict) and "token_usage" in legacy:
        shown["llm_output"] = {k: v for k, v in legacy.items() if k != "token_usage"}
    return shown


# -- Answers ---------------------------------------------------------------


def is_openai_chat(fn: Callable[..., Any]) -> bool:
    """Whether ``fn`` is the call ``wrap_openai`` wraps for a chat completion."""
    target = inspect.unwrap(fn)
    module = getattr(target, "__module__", None) or ""
    return module.startswith("openai.resources.chat.completions") and (
        getattr(target, "__qualname__", "") in {"Completions.create", "AsyncCompletions.create"}
    )


def chat_completion(outputs: dict[str, Any]) -> Any:
    """The ``ChatCompletion`` that ``wrap_openai`` recorded as ``outputs``."""
    from openai.types.chat import ChatCompletion

    choices = outputs.get("choices")
    if not isinstance(choices, list) or not choices:
        raise CannotGiveBack("the recorded answer is no chat completion")
    if any("parsed" in (choice.get("message") or {}) for choice in choices):
        raise CannotGiveBack("answers of OpenAI's parse() are not supported yet")
    fields = {name: value for name, value in outputs.items() if name != "usage_metadata"}
    # The wrapper moved `usage` into LangSmith's own shape.
    if usage := outputs.get("usage_metadata"):
        fields["usage"] = {
            "prompt_tokens": usage.get("input_tokens", 0),
            "completion_tokens": usage.get("output_tokens", 0),
            "total_tokens": usage.get("total_tokens", 0),
        }
    try:
        return ChatCompletion.model_validate(fields)
    except pydantic.ValidationError:
        # Other providers behind this client say more than its types allow, and
        # the client itself does not check either.
        return ChatCompletion.construct(**fields)


def answer(fn: Callable[..., Any], outputs: dict[str, Any]) -> Any:
    """What ``fn`` returned when the SDK recorded ``outputs``.

    The SDK records a dictionary as it is and anything else as
    ``{"output": value}``. The return annotation says which it was, and the type.
    """
    expected = _hints(fn).get("return", Any)
    boxed = set(outputs) == {"output"}
    if expected is Any:
        return outputs["output"] if boxed else outputs
    candidates = [outputs] if not boxed or _is_mapping(expected) else [outputs["output"], outputs]
    for candidate in candidates:
        try:
            return _typed(expected, candidate)
        except CannotGiveBack:
            continue
    raise CannotGiveBack(f"the answer does not fit the return type {_name(expected)}")


def _is_mapping(expected: Any) -> bool:
    origin = typing.get_origin(expected) or expected
    return typing.is_typeddict(origin) or (
        isinstance(origin, type) and issubclass(origin, Mapping | pydantic.BaseModel)
    )


def _typed(expected: Any, value: Any) -> Any:
    try:
        return pydantic.TypeAdapter(expected).validate_json(json.dumps(value))
    except (pydantic.ValidationError, pydantic.errors.PydanticUserError) as error:
        raise CannotGiveBack(f"it does not fit the type {_name(expected)}") from error


def _hints(fn: Callable[..., Any]) -> dict[str, Any]:
    try:
        return typing.get_type_hints(inspect.unwrap(fn), include_extras=True)
    except Exception as error:
        raise CannotGiveBack(f"its type annotations cannot be read ({error})") from error


def _name(expected: Any) -> str:
    return getattr(expected, "__name__", None) or str(expected)


# -- Arguments -------------------------------------------------------------


def changed(recorded: dict[str, Any], edit: dict[str, Any]) -> dict[str, Any]:
    """The arguments an edit really changes."""
    return {
        name: value
        for name, value in edit.items()
        if name not in recorded or key(recorded[name]) != key(value)
    }


def bind(
    fn: Callable[..., Any],
    args: tuple[Any, ...],
    kwargs: dict[str, Any],
    values: dict[str, Any],
) -> tuple[tuple[Any, ...], dict[str, Any]]:
    """The call ``fn(*args, **kwargs)`` with the arguments named in ``values`` replaced."""
    signature = inspect.signature(fn)
    hints = {} if is_openai_chat(fn) else _hints(fn)
    call = signature.bind_partial(*args, **kwargs)
    rest = next(
        (p.name for p in signature.parameters.values() if p.kind is p.VAR_KEYWORD),
        None,
    )
    for name, value in values.items():
        parameter = signature.parameters.get(name)
        if parameter is None or parameter.kind is parameter.VAR_KEYWORD:
            if rest is None:
                raise CannotGiveBack(f"it takes no argument named {name}")
            call.arguments[rest] = {**call.arguments.get(rest, {}), name: value}
        elif parameter.kind is parameter.VAR_POSITIONAL:
            if not isinstance(value, list):
                raise CannotGiveBack(f"{name} has to be a list")
            call.arguments[name] = tuple(value)
        elif name in hints and hints[name] is not Any:
            try:
                call.arguments[name] = _typed(hints[name], value)
            except CannotGiveBack as error:
                raise CannotGiveBack(f"the argument {name}: {error}") from error
        else:
            call.arguments[name] = value
    return call.args, call.kwargs


def call_with(
    fn: Callable[..., Any], recorded: dict[str, Any]
) -> tuple[tuple[Any, ...], dict[str, Any]]:
    """The call the root's recorded inputs describe.

    The record holds the defaults too. One that is left out here keeps its real
    value, which for a client or a callback is no JSON at all.
    """
    parameters = inspect.signature(fn).parameters
    given = {
        name: value
        for name, value in recorded.items()
        if (parameter := parameters.get(name)) is None
        or parameter.default is parameter.empty
        or key(as_json(parameter.default)) != key(value)
    }
    return bind(fn, (), {}, given)
