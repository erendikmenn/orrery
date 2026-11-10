"""Usage extraction precedes pricing and merge; it never borrows from another event."""

import math
from decimal import ROUND_HALF_UP, Decimal

from .canonical import Json, loads

# A cost's typed column holds nanodollars below this many dollars.
_COST_LIMIT = 9_223_372_036


def token_count(value: Json, *, integral_floats: bool = True) -> int | None:
    """Spec: data-model.md#9-tokens-and-cost"""
    if isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value if 0 <= value < 2**64 else None
    if integral_floats and isinstance(value, float | Decimal):
        number = Decimal(str(value))
        if number.is_finite() and number == number.to_integral_value() and 0 <= number < 2**64:
            return int(number)
    return None


def _object(value: Json) -> dict[str, Json]:
    return value if isinstance(value, dict) else {}


def _cost(value: Json) -> Decimal | None:
    """The typed cost: the binary64 product of the value and 10^9, rounded half
    away from zero, in dollars. A value that does not fit or rounds below zero
    is refused.

    Spec: data-model.md#9-tokens-and-cost
    """
    if isinstance(value, bool) or not isinstance(value, int | float | Decimal):
        return None
    number = float(value)
    if not math.isfinite(number) or abs(number) >= _COST_LIMIT:
        return None
    nanos = Decimal(number * 1e9).to_integral_value(rounding=ROUND_HALF_UP)
    if nanos < 0:
        return None
    return abs(nanos).scaleb(-9)


def langsmith_usage(outputs: Json, extra: Json, *, integral_floats: bool = True) -> dict[str, Json]:
    """Return normalized token/cost fields and the selected whole usage_details object.

    Spec: data-model.md#9-tokens-and-cost
    """
    out, metadata = _object(outputs), _object(_object(extra).get("metadata"))
    usage = out.get("usage_metadata")
    if not isinstance(usage, dict):
        usage = metadata.get("usage_metadata")
    legacy = not isinstance(usage, dict)
    if legacy:
        usage = _object(out.get("llm_output")).get("token_usage")
    if not isinstance(usage, dict):
        return {}
    result: dict[str, Json] = {"usage_details": usage}
    for target, source in (
        ("prompt_tokens", "prompt_tokens" if legacy else "input_tokens"),
        ("completion_tokens", "completion_tokens" if legacy else "output_tokens"),
        ("total_tokens", "total_tokens"),
    ):
        count = token_count(usage.get(source), integral_floats=integral_floats)
        if count is not None:
            result[target] = count
    _fill_total(result)
    if not legacy:
        for target, source in (
            ("prompt_cost", "input_cost"),
            ("completion_cost", "output_cost"),
            ("total_cost", "total_cost"),
        ):
            cost = _cost(usage.get(source))
            if cost is not None:
                result[target] = cost
    return result


def _fill_total(result: dict[str, Json]) -> None:
    prompt, completion = result.get("prompt_tokens"), result.get("completion_tokens")
    if "total_tokens" not in result and isinstance(prompt, int) and isinstance(completion, int):
        if prompt + completion >= 2**64:
            return
        result["total_tokens"] = prompt + completion


def _json_object(value: Json) -> dict[str, Json]:
    if isinstance(value, str):
        try:
            return _object(loads(value))
        except ValueError:
            return {}
    return _object(value)


def otel_usage(attributes: dict[str, Json], *, embedding: bool = False) -> dict[str, Json]:
    """Normalize the token/cost attribute families named in data-model 9.

    `embedding` says the span is an embedding of data-model 4.2 rule 6, the one place
    an `ai.usage.*` attribute counts: its `ai.usage.tokens` is the last input source.

    Spec: data-model.md#9-tokens-and-cost
    """
    fallback = _json_object(attributes.get("langfuse.observation.usage_details"))
    result: dict[str, Json] = {}
    detail: dict[str, Json] = {}
    for target, names, fallback_names, detail_name in (
        (
            "prompt_tokens",
            (
                "gen_ai.usage.input_tokens",
                "gen_ai.usage.prompt_tokens",
                "llm.token_count.prompt",
                *(("ai.usage.tokens",) if embedding else ()),
            ),
            ("input", "prompt_tokens"),
            "input_tokens",
        ),
        (
            "completion_tokens",
            (
                "gen_ai.usage.output_tokens",
                "gen_ai.usage.completion_tokens",
                "llm.token_count.completion",
            ),
            ("output", "completion_tokens"),
            "output_tokens",
        ),
        (
            "total_tokens",
            ("gen_ai.usage.total_tokens", "llm.usage.total_tokens", "llm.token_count.total"),
            ("total", "total_tokens"),
            "total_tokens",
        ),
    ):
        for raw in [
            *(attributes.get(name) for name in names),
            *(fallback.get(name) for name in fallback_names),
        ]:
            count = token_count(raw, integral_floats=True)
            if count is not None:
                result[target] = detail[detail_name] = count
                break
    _fill_total(result)
    if "total_tokens" in result:
        detail["total_tokens"] = result["total_tokens"]
    for group, mappings, fallback_key in (
        (
            "input_token_details",
            {
                "cache_read": (
                    "gen_ai.usage.cache_read.input_tokens",
                    "gen_ai.usage.cache_read_input_tokens",
                    "llm.token_count.prompt_details.cache_read",
                ),
                "cache_creation": (
                    "gen_ai.usage.cache_write.input_tokens",
                    "gen_ai.usage.cache_creation.input_tokens",
                    "gen_ai.usage.cache_creation_input_tokens",
                    "llm.token_count.prompt_details.cache_write",
                ),
                "audio": (
                    "gen_ai.usage.audio.input_tokens",
                    "llm.token_count.prompt_details.audio",
                ),
            },
            "prompt_tokens_details",
        ),
        (
            "output_token_details",
            {
                "reasoning": (
                    "gen_ai.usage.reasoning.output_tokens",
                    "gen_ai.usage.reasoning_tokens",
                    "llm.usage.reasoning_tokens",
                    "llm.token_count.completion_details.reasoning",
                ),
                "audio": (
                    "gen_ai.usage.audio.output_tokens",
                    "llm.token_count.completion_details.audio",
                ),
            },
            "completion_tokens_details",
        ),
    ):
        counts: dict[str, Json] = {}
        fallback_detail = _object(fallback.get(fallback_key))
        for name, aliases in mappings.items():
            fallback_name = "cached_tokens" if name == "cache_read" else name + "_tokens"
            for raw in [
                *(attributes.get(alias) for alias in aliases),
                fallback_detail.get(fallback_name),
            ]:
                count = token_count(raw, integral_floats=True)
                if count is not None:
                    counts[name] = count
                    break
        if counts:
            detail[group] = counts
    cost_fallback = _json_object(attributes.get("langfuse.observation.cost_details"))
    for target, attribute, source in (
        ("prompt_cost", "llm.cost.prompt", "input"),
        ("completion_cost", "llm.cost.completion", "output"),
        ("total_cost", "llm.cost.total", "total"),
    ):
        for raw in (attributes.get(attribute), cost_fallback.get(source)):
            cost = _cost(raw)
            if cost is not None:
                # From OTLP mapping 6 the detail is the source number.
                result[target] = cost
                detail[source + "_cost"] = raw
                break
    if detail:
        result["usage_details"] = detail
    return result
