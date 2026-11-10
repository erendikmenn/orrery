from dataclasses import replace
from decimal import Decimal, localcontext
from uuid import UUID

import pytest

from orrery_oracle.model.events import Envelope, Identity, make_event
from orrery_oracle.model.ids import uuid7
from orrery_oracle.model.pricing import (
    Price,
    PricingPolicy,
    choose_price,
    pattern_matches,
    price_event,
)
from orrery_oracle.model.usage import langsmith_usage, otel_usage, token_count

D = Decimal
T = 1_798_000_000_000_000
IDENTITY = Identity(UUID(int=1), UUID(int=2), UUID(int=3), UUID(int=3), T)
ENV = Envelope(uuid7(T // 1000, 0), T + 10, IDENTITY.workspace_id, T, 1)
PRICE = Price(UUID(int=1), None, "toy", T, T, D("1"), D("2"))


def event(**fields):
    return make_event(
        IDENTITY,
        ENV,
        0,
        "start",
        "langsmith",
        {
            "run_type": "llm",
            "model": "toy-model",
            "provider": "Example",
            "prompt_tokens": 1000,
            **fields,
        },
    )


def test_usage_precedence_and_legacy_shapes():
    outputs = {
        "usage_metadata": {
            "input_tokens": 2,
            "output_tokens": 3,
            "input_cost": D("0.1"),
            "input_token_details": {"cache_read": 1},
        },
        "llm_output": {"token_usage": {"prompt_tokens": 200}},
    }
    extra = {"metadata": {"usage_metadata": {"input_tokens": 100}}}
    result = langsmith_usage(outputs, extra)
    assert result["prompt_tokens"] == 2
    assert result["completion_tokens"] == 3
    assert result["total_tokens"] == 5
    assert result["prompt_cost"] == D("0.1")
    assert result["usage_details"] == outputs["usage_metadata"]
    assert langsmith_usage({"usage_metadata": {}}, extra) == {"usage_details": {}}
    assert langsmith_usage({}, extra)["prompt_tokens"] == 100
    assert (
        langsmith_usage(
            {"llm_output": {"token_usage": {"prompt_tokens": 7, "completion_tokens": 8}}}, {}
        )["total_tokens"]
        == 15
    )
    assert langsmith_usage({}, {}) == {}


@pytest.mark.parametrize("value", [-1, True, 1.5, "3", None, 2**64])
def test_invalid_counts(value):
    assert token_count(value) is None
    assert token_count(value, integral_floats=True) is None


def test_otel_usage_aliases_fallback_and_details():
    result = otel_usage(
        {
            "gen_ai.usage.input_tokens": -1,
            "gen_ai.usage.prompt_tokens": 10.0,
            "llm.token_count.prompt": 90,
            "langfuse.observation.usage_details": (
                '{"output":3,"prompt_tokens_details":{"cached_tokens":2}}'
            ),
            "gen_ai.usage.reasoning_tokens": 1,
            "llm.cost.prompt": D("0.1"),
            "langfuse.observation.cost_details": '{"output":0.2}',
        }
    )
    assert result["prompt_tokens"] == 10
    assert result["completion_tokens"] == 3
    assert result["total_tokens"] == 13
    assert result["prompt_cost"] == D("0.1")
    assert result["completion_cost"] == D("0.2")
    assert result["usage_details"]["input_token_details"] == {"cache_read": 2}
    assert result["usage_details"]["output_token_details"] == {"reasoning": 1}
    assert token_count(3.0, integral_floats=False) is None
    assert token_count(3.0, integral_floats=True) == 3


def test_price_selection_order_each_component():
    base = replace(PRICE, priority=100)
    workspace = replace(PRICE, workspace_id=IDENTITY.workspace_id, priority=-10)
    assert choose_price(event(), [base, workspace]) == workspace
    preferred = [
        replace(PRICE, priority=1),
        replace(PRICE, valid_from_us=T - 1),
        replace(PRICE, created_at_us=T + 1),
        replace(PRICE, id=UUID(int=2)),
    ]
    alternatives = [PRICE, replace(PRICE, valid_from_us=T - 2), PRICE, PRICE]
    for high, low in zip(preferred, alternatives, strict=True):
        assert choose_price(event(), [low, high]) == high
    disqualified = [
        replace(PRICE, workspace_id=UUID(int=99)),
        replace(PRICE, valid_from_us=T + 1),
        replace(PRICE, created_at_us=T + 11),
        replace(PRICE, provider="Other"),
        replace(PRICE, model_pattern="^other$"),
    ]
    assert choose_price(event(), disqualified) is None
    matching_provider = replace(PRICE, provider="eXAMPLE")
    assert choose_price(event(), [matching_provider]) == matching_provider
    assert choose_price(event(provider=None), [matching_provider]) is None
    assert choose_price(event(provider="ä"), [replace(PRICE, provider="Ä")]) is None


def test_producer_cost_suppresses_every_computed_part():
    assert price_event(event(total_cost=D("0.0123456789"), completion_tokens=2), [PRICE]) == {
        "total_cost": D("0.0123456789")
    }
    assert price_event(event(prompt_cost=D(0)), [PRICE]) == {"prompt_cost": D(0)}


@pytest.mark.parametrize(
    "fields",
    [
        {"run_type": "chain"},
        {"run_type": None},
        {"model": None},
        {"prompt_tokens": None, "total_tokens": 100},
    ],
)
def test_unpriceable_event_stays_unknown(fields):
    assert price_event(event(**fields), [PRICE]) == {}


def test_exact_greedy_cost_and_ambient_context_independence():
    price = replace(
        PRICE,
        input_usd_per_million=D(10),
        output_usd_per_million=D(20),
        input_price_details={"cache_read": D(1), "cache_creation": D(5)},
        output_price_details={"reasoning": D(30)},
    )
    row = event(
        prompt_tokens=100,
        completion_tokens=50,
        usage_details={
            "input_token_details": {"cache_read": 30, "cache_creation": 20},
            "output_token_details": {"reasoning": 10},
        },
    )
    # Input = (20*5 + 30*1 + 50*10)/1e6; output = (10*30 + 40*20)/1e6.
    with localcontext() as context:
        context.prec = 3
        result = price_event(row, [price])
    assert result == {
        "prompt_cost": D("0.000630000"),
        "completion_cost": D("0.001100000"),
        "total_cost": D("0.001730000"),
    }
    assert price_event(event(run_type="embedding", prompt_tokens=0), [PRICE])["total_cost"] == D(0)
    assert price_event(event(), []) == {}


def test_half_up_and_explicit_detail_policies():
    price = replace(PRICE, input_usd_per_million=D("0.0005"))
    assert price_event(event(prompt_tokens=1), [price])["prompt_cost"] == D("0.000000001")
    overlapping = replace(PRICE, input_price_details={"z": D(10), "a": D(1)})
    row = event(prompt_tokens=10, usage_details={"input_token_details": {"a": 10, "z": 10}})
    assert price_event(row, [overlapping])["prompt_cost"] == D("0.000010000")
    assert price_event(row, [overlapping], PricingPolicy(detail_order="insertion"))[
        "prompt_cost"
    ] == D("0.000100000")
    price = replace(price, input_price_details={"a": D("0.0005")})
    row = event(prompt_tokens=2, usage_details={"input_token_details": {"a": 1}})
    assert price_event(row, [price])["prompt_cost"] == D("0.000000002")
    assert price_event(row, [price], PricingPolicy(rounding="per_part"))["prompt_cost"] == D(
        "0.000000001"
    )


def test_portable_pattern_subset_is_explicit():
    assert pattern_matches("toy", "prefix-toy-model")
    assert pattern_matches(r"^(toy|mini)-[0-9]{1,3}$", "toy-12")
    assert not pattern_matches("^toy$", "toy-model")
    for pattern in (r"(?=toy)", r"(toy)\1", r"(a+)+", r"\p{L}"):
        with pytest.raises(ValueError, match="portable subset"):
            pattern_matches(pattern, "toy")


def test_a_typed_cost_rounds_the_binary64_product_and_the_detail_keeps_the_source():
    result = otel_usage({"llm.cost.total": 0.023993399999999998, "llm.cost.prompt": 4e-10})
    assert result["total_cost"] == D("0.0239934")
    assert result["prompt_cost"] == D(0)
    assert result["usage_details"] == {"input_cost": 4e-10, "total_cost": 0.023993399999999998}
    # Its exact value lies below the half nanodollar, its binary64 product on it.
    assert otel_usage({"llm.cost.total": 884.1079958715})["total_cost"] == D("884.107995872")
    assert otel_usage({"llm.cost.total": -1e-10})["total_cost"] == D(0)
    for refused in (-0.1, 1e10, float("inf"), "0.1", True):
        assert "total_cost" not in otel_usage({"llm.cost.total": refused}), refused
