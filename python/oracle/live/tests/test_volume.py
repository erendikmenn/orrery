"""Price rows, entry-point accounting and supplemental servers, offline."""

from decimal import Decimal
from uuid import UUID

import pytest
from orrery_oracle_live.domains.runner import entry_points, writes
from orrery_oracle_live.drivers import Operation
from orrery_oracle_live.machine import entry_point
from orrery_oracle_live.normalize import normalize
from orrery_oracle_live.prices import from_api, matcher, priced

from orrery_oracle.model.events import Envelope
from orrery_oracle.model.ids import Segment, build_dotted_order, uuid7

WORKSPACE = "00000000-0000-4000-8000-0000000000aa"
SESSION = "00000000-0000-4000-8000-0000000000bb"
RUN = UUID("00000000-0000-4000-8000-0000000000cc")


def row(**changes):
    return {
        "id": "00000000-0000-4000-8000-000000000001",
        "workspace_id": WORKSPACE,
        "model_pattern": r"^oracle\-a$",
        "valid_from": None,
        "created_at": "1970-01-01T00:00:00.000500Z",
        "input_usd_per_million": Decimal("1.25"),
        "output_usd_per_million": Decimal("10"),
        "input_price_details": {"cache_read": Decimal("0.125")},
        "output_price_details": {},
        "provider": None,
        "priority": 0,
        **changes,
    }


def test_an_api_row_is_the_models_price():
    price = from_api(row())
    assert price.workspace_id == UUID(WORKSPACE)
    assert price.created_at_us == 500
    assert price.valid_from_us == 0
    assert price.input_price_details == {"cache_read": Decimal("0.125")}
    assert from_api(row(workspace_id=None, valid_from="1970-01-01T00:00:01Z")).valid_from_us == (
        1_000_000
    )


def test_the_seeded_patterns_match_and_other_syntax_is_refused():
    seeded = r"^(?:openai/)?gpt-5\.4-nano(?:-\d{4}-\d{2}-\d{2}|-\d{8})?$"
    assert matcher(seeded, "gpt-5.4-nano")
    assert matcher(seeded, "openai/gpt-5.4-nano-20260101")
    assert not matcher(seeded, "gpt-5x4-nano")
    for refused in (r"^(?=a)a$", r"^(a)\1$", r"^\p{L}$", r"(?i)a"):
        with pytest.raises(ValueError, match="portable subset"):
            matcher(refused, "a")


def prediction(outputs, model="oracle-a"):
    start = 400
    fields = {
        "id": str(RUN),
        "trace_id": str(RUN),
        "session_id": SESSION,
        "start_time": "1970-01-01T00:00:00.000400Z",
        "dotted_order": build_dotted_order((Segment(start, RUN),)),
        "run_type": "llm",
        "extra": {"metadata": {"ls_model_name": model}},
        "outputs": outputs,
    }
    env = Envelope(uuid7(1, 1), 1_000, UUID(WORKSPACE), 20, 1, mapping_rules=5)
    return normalize(Operation("post", fields), env, 0)


def test_a_run_without_cost_is_priced_with_its_cache_detail():
    usage = {"input_tokens": 1_000_000, "output_tokens": 0}
    usage["input_token_details"] = {"cache_read": 400_000}
    values = priced(prediction({"usage_metadata": usage}), [from_api(row())]).event.values
    # 600,000 at 1.25 and 400,000 at 0.125 per million.
    assert values["prompt_cost"] == Decimal("0.8")
    assert values["completion_cost"] == Decimal("0")
    assert values["total_cost"] == Decimal("0.8")


def test_producer_costs_unknown_models_and_later_rows_price_nothing():
    stated = {"usage_metadata": {"input_tokens": 5, "output_tokens": 5, "total_cost": 0.5}}
    assert priced(prediction(stated), [from_api(row())]).event.values["total_cost"] == Decimal(
        "0.5"
    )
    plain = {"usage_metadata": {"input_tokens": 5, "output_tokens": 5}}
    for subject, prices in (
        (prediction(plain, "oracle-b"), [from_api(row())]),
        (prediction(plain), [from_api(row(created_at="1970-01-01T00:00:00.002Z"))]),
        (prediction(plain), [from_api(row(valid_from="1970-01-01T00:00:00.001Z"))]),
    ):
        assert "total_cost" not in priced(subject, prices).event.values


@pytest.mark.parametrize(
    ("method", "path", "expected"),
    [
        ("POST", "/langsmith/runs/multipart", "E1"),
        ("POST", "/langsmith/runs/batch", "E2"),
        ("POST", "/langsmith/runs", "E3"),
        ("PATCH", "/langsmith/runs/" + str(RUN), "E3"),
        ("POST", "/v1/traces", "E4"),
        ("POST", "/langsmith/otel/v1/traces", "E4"),
        ("POST", "/api/v1/model-prices", "E12"),
        ("PATCH", "/api/v1/projects/" + SESSION, "E13"),
        ("DELETE", "/langsmith/sessions/" + SESSION, "E13"),
        ("GET", "/langsmith/runs/" + str(RUN), None),
        ("POST", "/api/v1/runs/query", None),
    ],
)
def test_a_lockstep_write_names_its_entry_point(method, path, expected):
    assert entry_point(method, path) == expected


def test_a_domain_sequence_counts_its_writes_and_entry_points():
    log = [
        {"method": "POST", "path": "/api/v1/workspaces"},
        {"method": "POST", "path": "/api/v1/projects"},
        {"method": "POST", "path": "/langsmith/runs"},
        {"method": "POST", "path": "/api/v1/feedback"},
        {"method": "GET", "path": "/api/v1/feedback/x"},
        {"method": "POST", "path": "/api/v1/runs/query"},
        {"method": "POST", "path": "/api/v1/annotation-queues/q/items/next"},
        {"method": "POST", "path": "/api/v1/worker/jobs/lease"},
        {"method": "POST", "path": "/api/v1/worker/jobs/j/complete"},
        {"method": "PUT", "path": "/api/v1/evaluators/e"},
        {"method": "DELETE", "path": "/api/v1/projects/p"},
    ]
    # Creating a project is setup, not E13; deleting one is.
    assert entry_points(log) == {"E3", "E5", "E8", "E9", "E13"}
    assert writes(log) == 7
