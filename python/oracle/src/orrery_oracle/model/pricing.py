"""Decimal pricing with explicit policies for underspecified detail ordering."""

import re
from collections.abc import Callable, Iterable, Mapping
from dataclasses import dataclass, field
from decimal import ROUND_HALF_UP, Decimal, localcontext
from typing import Literal
from uuid import UUID

from .canonical import Json
from .events import Event
from .usage import token_count

NANO = Decimal("0.000000001")
MILLION = Decimal(1_000_000)
COST_FIELDS = ("prompt_cost", "completion_cost", "total_cost")


@dataclass(frozen=True)
class Price:
    """Spec: data-model.md#9-tokens-and-cost"""

    id: UUID
    workspace_id: UUID | None
    model_pattern: str
    valid_from_us: int
    created_at_us: int
    input_usd_per_million: Decimal
    output_usd_per_million: Decimal
    provider: str | None = None
    priority: int = 0
    input_price_details: Mapping[str, Decimal] = field(default_factory=dict)
    output_price_details: Mapping[str, Decimal] = field(default_factory=dict)

    def __post_init__(self) -> None:
        for price in (
            self.input_usd_per_million,
            self.output_usd_per_million,
            *self.input_price_details.values(),
            *self.output_price_details.values(),
        ):
            if not price.is_finite() or price < 0:
                raise ValueError("price must be finite and nonnegative")


@dataclass(frozen=True)
class PricingPolicy:
    """Spec: data-model.md#9-tokens-and-cost"""

    detail_order: Literal["sorted", "insertion"] = "sorted"
    rounding: Literal["per_component", "per_part"] = "per_component"


DEFAULT_POLICY = PricingPolicy()


def pattern_matches(pattern: str, model: str) -> bool:
    """Deliberately limited portable regex subset; unsupported syntax is a spec-gap signal.

    Supports literals, anchors, dot, character classes, alternation, groups, and
    bounded repeats on atoms. No unbounded repeats, group repeats, lookarounds,
    flags, backreferences, or engine-specific escapes. Callers may inject a
    separately verified Rust-compatible matcher into choose_price.
    Spec: data-model.md#9-tokens-and-cost
    """
    if len(pattern.encode()) > 4096:
        raise ValueError("pattern outside oracle portable subset")
    if re.search(r"\(\?|\)[{*+?]|\\(?:[1-9]|[AbBgGpPkKzZ])", pattern):
        raise ValueError("pattern outside oracle portable subset")
    in_class = False
    escaped = False
    for char in pattern:
        if escaped:
            if char.isalpha() and char not in "dnrt":
                raise ValueError("pattern outside oracle portable subset")
            escaped = False
        elif char == "\\":
            escaped = True
        elif char == "[":
            in_class = True
        elif char == "]":
            in_class = False
        elif not in_class and char in "*+?":
            raise ValueError("pattern outside oracle portable subset")
    return re.search(pattern, model) is not None


def _ascii_lower(value: str) -> str:
    return value.translate(
        str.maketrans("ABCDEFGHIJKLMNOPQRSTUVWXYZ", "abcdefghijklmnopqrstuvwxyz")
    )


def choose_price(
    event: Event, prices: Iterable[Price], *, matcher: Callable[[str, str], bool] = pattern_matches
) -> Price | None:
    """Spec: data-model.md#9-tokens-and-cost"""
    model, provider = event.values.get("model"), event.values.get("provider")
    if not isinstance(model, str):
        return None
    candidates = []
    for price in prices:
        if price.workspace_id not in (None, event.identity.workspace_id):
            continue
        if price.created_at_us > event.received_us or price.valid_from_us > event.identity.start_us:
            continue
        if price.provider is not None and (
            not isinstance(provider, str) or _ascii_lower(price.provider) != _ascii_lower(provider)
        ):
            continue
        if matcher(price.model_pattern, model):
            candidates.append(price)
    return max(
        candidates,
        key=lambda p: (
            p.workspace_id is not None,
            p.priority,
            p.valid_from_us,
            p.created_at_us,
            p.id.bytes,
        ),
        default=None,
    )


def _part(
    tokens: int, base: Decimal, prices: Mapping[str, Decimal], counts: Json, policy: PricingPolicy
) -> Decimal:
    details = counts if isinstance(counts, dict) else {}
    names = sorted(prices) if policy.detail_order == "sorted" else list(prices)
    remaining = tokens
    amounts = []
    with localcontext() as context:
        # UInt64 counts + Decimal(18,9) prices fit exactly, independent of caller context.
        context.prec = 80
        for name in names:
            count = min(token_count(details.get(name), integral_floats=True) or 0, remaining)
            amounts.append(Decimal(count) * prices[name] / MILLION)
            remaining -= count
        amounts.append(Decimal(remaining) * base / MILLION)
        if policy.rounding == "per_component":
            return sum(
                (value.quantize(NANO, rounding=ROUND_HALF_UP) for value in amounts), Decimal(0)
            )
        return sum(amounts, Decimal(0)).quantize(NANO, rounding=ROUND_HALF_UP)


def price_event(
    event: Event,
    prices: Iterable[Price],
    policy: PricingPolicy = DEFAULT_POLICY,
    *,
    matcher: Callable[[str, str], bool] = pattern_matches,
) -> dict[str, Json]:
    """Return only this event's known costs; one producer cost suppresses all computation.

    Spec: data-model.md#9-tokens-and-cost
    """
    supplied = {
        name: event.values[name] for name in COST_FIELDS if event.values.get(name) is not None
    }
    if supplied:
        return supplied
    if event.values.get("run_type") not in ("llm", "embedding"):
        return {}
    prompt = token_count(event.values.get("prompt_tokens"))
    completion = token_count(event.values.get("completion_tokens"))
    if prompt is None and completion is None:
        return {}
    price = choose_price(event, prices, matcher=matcher)
    if price is None:
        return {}
    usage = event.values.get("usage_details")
    details = usage if isinstance(usage, dict) else {}
    result: dict[str, Json] = {}
    parts = []
    if prompt is not None:
        amount = _part(
            prompt,
            price.input_usd_per_million,
            price.input_price_details,
            details.get("input_token_details"),
            policy,
        )
        result["prompt_cost"] = amount
        parts.append(amount)
    if completion is not None:
        amount = _part(
            completion,
            price.output_usd_per_million,
            price.output_price_details,
            details.get("output_token_details"),
            policy,
        )
        result["completion_cost"] = amount
        parts.append(amount)
    with localcontext() as context:
        context.prec = 80
        result["total_cost"] = sum(parts, Decimal(0))
    return result
