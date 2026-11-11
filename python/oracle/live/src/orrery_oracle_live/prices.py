"""Price rows the lockstep sends or reads, and the costs data-model 9 gives an event.

Spec: data-model 9 (tokens and cost); OpenAPI `ModelPrice`, `createModelPrice`.
Workspace rows come from the lockstep's own `POST /api/v1/model-prices` answers,
global rows from the read of the same endpoint at campaign start: a price row is
input configuration, like a credential, and the model only reads what it says.
"""

import re
from dataclasses import replace
from decimal import Decimal
from uuid import UUID

from orrery_oracle.model.canonical import Json, loads
from orrery_oracle.model.events import timestamp_us
from orrery_oracle.model.pricing import Price, pattern_matches, price_event

from .drivers import Driver, object_json
from .normalize import Prediction

# Constructs a seeded global pattern uses that Python's `re` and the Rust `regex` crate
# read alike: non-capturing groups, classes, `\d`, `\.`, bounded repeats and `?`. Anything
# else (lookaround, backreferences, Unicode classes, flags) is refused, not guessed.
_REFUSED = re.compile(r"\(\?[^:]|\\[1-9pPkKbBAzZG]|\(\?<")


def matcher(pattern: str, model: str) -> bool:
    """The portable subset of the core model, widened to the seeded global rows."""
    try:
        return pattern_matches(pattern, model)
    except ValueError:
        if _REFUSED.search(pattern) or len(pattern.encode()) > 4096:
            raise
        return re.search(pattern, model) is not None


def _decimal(value: Json) -> Decimal:
    if isinstance(value, bool) or not isinstance(value, int | float | Decimal):
        raise ValueError("price amount must be a number")
    return Decimal(str(value))


def _details(value: Json) -> dict[str, Decimal]:
    if value is None:
        return {}
    return {str(key): _decimal(item) for key, item in object_json(value).items()}


def from_api(row: Json) -> Price:
    """An OpenAPI `ModelPrice` as the core model's `Price`."""
    data = object_json(row)
    workspace = data.get("workspace_id")
    valid_from = data.get("valid_from")
    provider = data.get("provider")
    return Price(
        id=UUID(str(data["id"])),
        workspace_id=UUID(str(workspace)) if workspace else None,
        model_pattern=str(data["model_pattern"]),
        valid_from_us=timestamp_us(str(valid_from)) if valid_from else 0,
        created_at_us=timestamp_us(str(data["created_at"])),
        input_usd_per_million=_decimal(data["input_usd_per_million"]),
        output_usd_per_million=_decimal(data["output_usd_per_million"]),
        provider=str(provider) if provider else None,
        priority=int(str(data.get("priority", 0))),
        input_price_details=_details(data.get("input_price_details")),
        output_price_details=_details(data.get("output_price_details")),
    )


def global_rows(driver: Driver) -> list[Price]:
    """Every global row (`workspace_id` null) the default workspace lists."""
    rows: list[Price] = []
    cursor: str | None = None
    for _ in range(100):
        path = "/api/v1/model-prices?limit=100" + (f"&cursor={cursor}" if cursor else "")
        answer = driver.api("GET", path)
        if answer.status != 200:
            raise RuntimeError("model price listing failed")
        page = object_json(answer.body)
        items = page.get("items", [])
        if not isinstance(items, list):
            raise RuntimeError("model price page has no items")
        rows.extend(
            from_api(item) for item in items if object_json(item).get("workspace_id") is None
        )
        next_cursor = page.get("next_cursor")
        if not isinstance(next_cursor, str):
            return rows
        cursor = next_cursor
    raise RuntimeError("model price listing does not end")


def priced(prediction: Prediction, prices: list[Price]) -> Prediction:
    """The prediction with the costs section 9 computes when the producer sent none."""
    event = prediction.event
    if any(event.values.get(name) is not None for name in ("prompt_cost", "completion_cost")):
        return prediction
    if event.values.get("total_cost") is not None:
        return prediction
    # `normalize` stores `usage_details` as its JSON text; section 9 reads its counts.
    usage = event.values.get("usage_details")
    reading = (
        replace(event, values={**event.values, "usage_details": loads(usage)})
        if isinstance(usage, str)
        else event
    )
    costs = price_event(reading, prices, matcher=matcher)
    if not costs:
        return prediction
    return replace(prediction, event=replace(event, values={**event.values, **costs}))
