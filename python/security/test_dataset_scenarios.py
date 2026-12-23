"""Dataset, annotation and query scenarios (DS, AQ, FB, QY) through both APIs."""

from __future__ import annotations

import json
import re
from datetime import datetime, timedelta
from typing import Any
from urllib.parse import urlencode

import httpx
import pytest
import yaml

from security.contracts import OPENAPI
from security.stack import Stack, Tenant, timestamp, uid
from security.test_limit_payloads import otlp
from security.test_limits import run_body


def new_dataset(stack: Stack, tenant: Tenant) -> str:
    return str(stack.create(tenant, "/api/v1/datasets", {"name": uid()})["id"])


def examples_path(dataset: str) -> str:
    return f"/langsmith/v1/platform/datasets/{dataset}/examples"


def attachment_bytes(stack: Stack, tenant: Tenant, example: str) -> dict[str, bytes]:
    read = stack.request(tenant, "GET", "/langsmith/examples/" + example)
    assert read.status_code == 200
    urls = read.json()["attachment_urls"]
    return {
        name.removeprefix("attachment."): stack.http.get(entry["presigned_url"]).content
        for name, entry in urls.items()
    }


def test_ds03_retain_rename_and_a_clashing_upload_leave_the_expected_survivors(
    stack: Stack,
) -> None:
    tenant = stack.tenants[0]
    dataset = new_dataset(stack, tenant)
    example = uid()
    created = stack.multipart(
        tenant,
        examples_path(dataset),
        [
            (example, b"{}", "application/json"),
            (example + ".inputs", b'{"q":1}', "application/json"),
            (example + ".attachment.one", b"first", "text/plain"),
            (example + ".attachment.two", b"second", "text/plain"),
            (example + ".attachment.three", b"third", "text/plain"),
        ],
    )
    assert created.status_code == 200, created.text[:200]
    operations = {"rename": {"one": "renamed"}, "retain": ["two"]}
    updated = stack.multipart(
        tenant,
        examples_path(dataset),
        [
            (example, b"{}", "application/json"),
            (
                example + ".attachments_operations",
                json.dumps(operations).encode(),
                "application/json",
            ),
            (example + ".attachment.two", b"uploaded", "text/plain"),
        ],
        method="PATCH",
    )
    assert updated.status_code == 200, updated.text[:200]
    assert attachment_bytes(stack, tenant, example) == {"renamed": b"first", "two": b"uploaded"}


def test_ds09_an_example_from_a_run_copies_its_whole_output_and_attachments(stack: Stack) -> None:
    tenant = stack.tenants[0]
    run = run_body()
    run["outputs"] = {"text": "x" * 70000}
    identifier = run["id"]
    response = stack.multipart(
        tenant,
        "/langsmith/runs/multipart",
        [
            ("post." + identifier, json.dumps(run).encode(), "application/json"),
            ("attachment." + identifier + ".left", b"left bytes", "text/plain"),
            ("attachment." + identifier + ".right", b"right bytes", "text/plain"),
        ],
    )
    assert response.status_code == 202
    read = stack.request(tenant, "GET", f"/api/v1/runs/{identifier}")
    assert read.json()["outputs"]["offloaded"] is True
    dataset = new_dataset(stack, tenant)
    example = uid()
    main = {"source_run_id": identifier, "use_source_run_io": True}
    created = stack.multipart(
        tenant, examples_path(dataset), [(example, json.dumps(main).encode(), "application/json")]
    )
    assert created.status_code == 200, created.text[:200]
    stored = stack.request(tenant, "GET", "/langsmith/examples/" + example).json()
    assert stored["outputs"] == run["outputs"]
    assert stored["inputs"] == run["inputs"]
    assert attachment_bytes(stack, tenant, example) == {
        "left": b"left bytes",
        "right": b"right bytes",
    }


def test_ds10_a_bulk_delete_across_two_datasets_is_one_version_each(stack: Stack) -> None:
    tenant = stack.tenants[0]
    datasets = [new_dataset(stack, tenant) for _ in range(2)]
    ids = []
    for dataset in datasets:
        created = stack.create(
            tenant, f"/api/v1/datasets/{dataset}/examples", {"examples": [{"inputs": {"q": 1}}]}
        )
        ids.append(created["example_ids"][0])

    def versions(dataset: str) -> int:
        read = stack.request(tenant, "GET", f"/langsmith/datasets/{dataset}/versions")
        assert read.status_code == 200
        return len(read.json())

    before = [versions(dataset) for dataset in datasets]
    query = urlencode([("example_ids", identifier) for identifier in ids])
    deleted = stack.request(tenant, "DELETE", "/langsmith/examples?" + query)
    assert deleted.status_code == 200
    assert [versions(dataset) for dataset in datasets] == [count + 1 for count in before]
    for identifier in ids:
        assert stack.request(tenant, "GET", "/langsmith/examples/" + identifier).status_code == 404


def test_ds12_too_many_splits_and_attachments_are_refused(stack: Stack) -> None:
    tenant = stack.tenants[0]
    dataset = new_dataset(stack, tenant)
    path = f"/api/v1/datasets/{dataset}/examples"
    before = stack.snapshot()
    refused = stack.request(
        tenant,
        "POST",
        path,
        body={"examples": [{"inputs": {}, "splits": [f"s{i}" for i in range(65)]}]},
    )
    assert refused.status_code == 400
    assert before == stack.snapshot()
    example = uid()
    parts = [
        (example, b"{}", "application/json"),
        (example + ".inputs", b"{}", "application/json"),
    ] + [(f"{example}.attachment.a{i}", b"x", "text/plain") for i in range(101)]
    before = stack.snapshot()
    answer = stack.multipart(tenant, examples_path(dataset), parts)
    assert answer.status_code == 422
    assert before == stack.snapshot()


def test_ds12_a_split_named_base_is_the_default_split(stack: Stack) -> None:
    tenant = stack.tenants[0]
    dataset = new_dataset(stack, tenant)
    path = f"/api/v1/datasets/{dataset}/examples"
    named = stack.request(
        tenant, "POST", path, body={"examples": [{"inputs": {}, "splits": ["base"]}]}
    )
    assert named.status_code == 201, named.text[:200]
    defaulted = stack.request(tenant, "POST", path, body={"examples": [{"inputs": {}}]})
    assert defaulted.status_code == 201, defaulted.text[:200]
    listed = stack.request(tenant, "GET", path + "?split=base")
    assert listed.status_code == 200
    assert {item["id"] for item in listed.json()["items"]} == {
        *named.json()["example_ids"],
        *defaulted.json()["example_ids"],
    }
    assert [item["splits"] for item in listed.json()["items"]] == [["base"], ["base"]]
    assert stack.request(tenant, "GET", f"/api/v1/datasets/{dataset}").json()["splits"] == ["base"]


def test_ds12_an_empty_langsmith_split_list_leaves_the_example_in_base(stack: Stack) -> None:
    tenant = stack.tenants[0]
    dataset = new_dataset(stack, tenant)

    def multipart(method: str, example: str, main: dict[str, Any]) -> None:
        parts = [(example, json.dumps(main).encode(), "application/json")]
        if method == "POST":
            parts.append((example + ".inputs", b"{}", "application/json"))
        answer = stack.multipart(tenant, examples_path(dataset), parts, method=method)
        assert answer.status_code == 200, answer.text[:200]

    def legacy(split: Any) -> str:
        body = {"dataset_id": dataset, "inputs": {}, "split": split}
        answer = stack.request(tenant, "POST", "/langsmith/examples", body=body)
        assert answer.status_code == 200, answer.text[:200]
        return str(answer.json()["id"])

    def metadata(example: str) -> Any:
        read = stack.request(tenant, "GET", "/langsmith/examples/" + example)
        assert read.status_code == 200, read.text[:200]
        return read.json()["metadata"]

    created = uid()
    multipart("POST", created, {"split": [], "metadata": {"dataset_split": ["train"], "k": 1}})
    assert metadata(created) == {"k": 1, "dataset_split": ["base"]}
    assert metadata(legacy([])) == {"dataset_split": ["base"]}

    updated = uid()
    multipart("POST", updated, {"split": ["train"]})
    assert metadata(updated) == {"dataset_split": ["train"]}
    multipart("PATCH", updated, {"split": []})
    assert metadata(updated) == {"dataset_split": ["base"]}
    example = legacy(["train"])
    answer = stack.request(tenant, "PATCH", "/langsmith/examples/" + example, body={"split": []})
    assert answer.status_code == 200, answer.text[:200]
    assert metadata(example) == {"dataset_split": ["base"]}
    assert stack.request(tenant, "GET", f"/api/v1/datasets/{dataset}").json()["splits"] == ["base"]


def test_ds14_a_write_failing_after_its_attachments_leaves_no_reference(stack: Stack) -> None:
    tenant = stack.tenants[0]
    dataset = new_dataset(stack, tenant)
    example = uid()
    rows = "SELECT count(*) FROM example_revisions WHERE example_id='" + example + "'"
    answer = stack.multipart(
        tenant,
        examples_path(dataset),
        [
            (example, b"{}", "application/json"),
            (example + ".inputs", b"{}", "application/json"),
            (example + ".attachment.kept", b"uploaded before the failure", "text/plain"),
            (example + ".outputs", b"[not an object]", "application/json"),
        ],
    )
    assert answer.status_code == 422
    assert stack.sql(rows) == "0"
    assert stack.request(tenant, "GET", "/langsmith/examples/" + example).status_code == 404
    versions = stack.request(tenant, "GET", f"/langsmith/datasets/{dataset}/versions").json()
    assert versions == []


def thread_run(stack: Stack, tenant: Tenant, thread: str) -> str:
    body = otlp({"session.id": thread})
    span = body["resourceSpans"][0]["scopeSpans"][0]["spans"][0]
    span["name"] = marker = uid()
    assert stack.request(tenant, "POST", "/v1/traces", body=body).status_code == 200
    [row] = stack.ch(f"SELECT project_id FROM run_events WHERE name='{marker}' FORMAT JSONEachRow")
    return str(row["project_id"])


def rubric(stack: Stack, tenant: Tenant) -> tuple[str, str]:
    key = "aq-" + uid()
    stack.create(
        tenant,
        f"/api/v1/feedback-configs/{key}",
        {"config": {"type": "continuous", "min": 0, "max": 1}},
        "PUT",
    )
    queue = stack.create(
        tenant,
        "/api/v1/annotation-queues",
        {"name": uid(), "rubric_items": [{"feedback_key": key, "is_required": True}]},
    )
    return str(queue["id"]), key


def test_aq02_fb15_a_thread_item_of_an_otlp_thread_lands_in_thread_stats(stack: Stack) -> None:
    tenant = stack.tenants[0]
    thread = "thread-" + uid()
    project = thread_run(stack, tenant, thread)
    queue, key = rubric(stack, tenant)
    added = stack.create(
        tenant,
        f"/api/v1/annotation-queues/{queue}/items",
        {"items": [{"target_kind": "thread", "project_id": project, "thread_id": thread}]},
    )
    item = added["items"][0]["id"]
    submitted = stack.request(
        tenant,
        "POST",
        f"/api/v1/annotation-queues/{queue}/items/{item}/submit",
        body={"status": "completed", "scores": [{"key": key, "score": 1}]},
    )
    assert submitted.status_code == 200, submitted.text[:200]
    assert submitted.json()["feedback"][0]["thread_id"] == thread
    read = stack.request(tenant, "GET", f"/api/v1/projects/{project}/threads/{thread}")
    assert read.status_code == 200
    assert read.json()["thread"]["feedback_stats"][key]["n"] == 1


def test_a_stats_quantile_is_the_exact_r7_value(stack: Stack) -> None:
    tenant = stack.tenants[0]
    project = stack.create(tenant, "/api/v1/projects", {"name": "quantile-" + uid()})
    start = datetime.fromisoformat(timestamp(-700).replace("Z", "+00:00"))
    runs = []
    for latency_ms in (100, 100, 100, 600100):
        run = run_body()
        end = start + timedelta(milliseconds=latency_ms)
        run.update(
            {
                "session_name": project["name"],
                "start_time": start.isoformat().replace("+00:00", "Z"),
                "end_time": end.isoformat().replace("+00:00", "Z"),
                "dotted_order": start.strftime("%Y%m%dT%H%M%S%fZ") + str(run["id"]),
            }
        )
        runs.append(run)
    sent = stack.request(tenant, "POST", "/langsmith/runs/batch", body={"post": runs, "patch": []})
    assert sent.status_code == 202, sent.text[:200]
    window = urlencode({"from": timestamp(-800), "to": timestamp(10), "interval": "1h"})
    stats = stack.request(tenant, "GET", f"/api/v1/projects/{project['id']}/stats?{window}")
    assert stats.status_code == 200, stats.text[:200]
    answer = stats.json()
    assert answer["totals"]["run_count"] == 4
    buckets = [bucket for bucket in answer["buckets"] if bucket["run_count"]]
    assert len(buckets) == 1
    for bucket in (answer["totals"], buckets[0]):
        assert bucket["latency_p99_ms"] == 582100, bucket
        assert bucket["latency_p50_ms"] == 100, bucket


def test_aq04_copying_an_offloaded_run_to_a_dataset_keeps_the_whole_value(stack: Stack) -> None:
    tenant = stack.tenants[0]
    run = run_body()
    run["outputs"] = {"text": "y" * 70000}
    run["end_time"] = run["start_time"]
    assert stack.request(tenant, "POST", "/langsmith/runs", body=run).status_code == 202
    queue, key = rubric(stack, tenant)
    dataset = new_dataset(stack, tenant)
    added = stack.create(
        tenant, f"/api/v1/annotation-queues/{queue}/items", {"run_ids": [run["id"]]}
    )
    item = added["items"][0]["id"]
    versions = stack.request(tenant, "GET", f"/langsmith/datasets/{dataset}/versions").json()
    submitted = stack.request(
        tenant,
        "POST",
        f"/api/v1/annotation-queues/{queue}/items/{item}/submit",
        body={
            "status": "completed",
            "scores": [{"key": key, "score": 1}],
            "add_to_dataset": True,
            "add_to_dataset_id": dataset,
        },
    )
    assert submitted.status_code == 200, submitted.text[:200]
    listed = stack.request(tenant, "GET", "/langsmith/examples?dataset=" + dataset).json()
    assert [example["outputs"] for example in listed] == [run["outputs"]]
    assert [example["inputs"] for example in listed] == [run["inputs"]]
    after = stack.request(tenant, "GET", f"/langsmith/datasets/{dataset}/versions").json()
    assert len(after) == len(versions) + 1


def rubric_without_config(stack: Stack, tenant: Tenant) -> Any:
    return stack.request(
        tenant,
        "POST",
        "/api/v1/annotation-queues",
        body={"name": uid(), "rubric_items": [{"feedback_key": "no-config-" + uid()}]},
    )


def test_aq05_a_rubric_key_without_a_config_is_refused_without_a_write(stack: Stack) -> None:
    tenant = stack.tenants[0]
    before = stack.snapshot()
    assert 400 <= rubric_without_config(stack, tenant).status_code < 500
    assert before == stack.snapshot()


@pytest.mark.xfail(
    strict=True,
    reason="AQ-05 finding, expires 2027-06-01: the refusal is a 404 not_found, which the "
    "operation declares only for an absent default dataset, while AQ-003 says 400",
)
def test_aq05_the_refusal_is_the_declared_400(stack: Stack) -> None:
    assert rubric_without_config(stack, stack.tenants[0]).status_code == 400


def run_fields() -> list[str]:
    document = yaml.safe_load(OPENAPI.read_text())
    return list(document["components"]["schemas"]["RunField"]["enum"])


#: api/openapi.yaml, RunFilter: which JSON type each field's values have.
FIELD_KINDS = {
    "id": "id",
    "name": "text",
    "run_type": "text",
    "status": "status",
    "start_time": "time",
    "end_time": "time",
    "latency_ms": "number",
    "first_token_time": "time",
    "prompt_tokens": "number",
    "completion_tokens": "number",
    "total_tokens": "number",
    "prompt_cost": "number",
    "completion_cost": "number",
    "total_cost": "number",
    "model": "text",
    "provider": "text",
    "thread_id": "text",
    "reference_example_id": "id",
    "trace_id": "id",
    "parent_run_id": "id",
    "error": "text",
    "is_root": "bool",
}
ORDERED = ("text", "time", "number")
RIGHT_VALUES = {
    "id": "018f0000-0000-7000-8000-000000000000",
    "text": "text",
    "status": "success",
    "time": "2026-01-01T00:00:00Z",
    "number": 1,
    "bool": True,
}


def wrong_scalars(kind: str, secret: str) -> list[object]:
    """JSON scalars of a type this kind of field does not take."""
    strings = [] if kind == "text" else [secret]
    numbers = [] if kind == "number" else [12345]
    booleans = [] if kind == "bool" else [True]
    return [*strings, *numbers, *booleans]


def filter_of(op: str, field: str, value: object) -> dict[str, object]:
    if op == "in":
        return {"op": op, "field": field, "values": [value]}
    return {"op": op, "field": field, "value": value}


def query(stack: Stack, tenant: Tenant, run_filter: object) -> httpx.Response:
    return stack.request(
        tenant,
        "POST",
        "/api/v1/runs/query",
        body={
            "project_ids": [tenant.ids["project_id"]],
            "time_range": {"from": timestamp(-60), "to": timestamp(60)},
            "filter": run_filter,
        },
    )


def query_text(stack: Stack, tenant: Tenant, run_filter: str) -> httpx.Response:
    """For what Python's json cannot write: `run_filter` goes out as it stands."""
    scope = {
        "project_ids": [tenant.ids["project_id"]],
        "time_range": {"from": timestamp(-60), "to": timestamp(60)},
    }
    return stack.request(
        tenant,
        "POST",
        "/api/v1/runs/query",
        content=f'{json.dumps(scope)[:-1]}, "filter": {run_filter}}}'.encode(),
        headers={"content-type": "application/json"},
    )


def names(answer: httpx.Response, field: str) -> bool:
    return re.search(rf"\b{field}\b", answer.json()["error"]["message"]) is not None


def test_the_field_table_is_the_contract_enum() -> None:
    assert sorted(FIELD_KINDS) == sorted(run_fields())


@pytest.mark.parametrize("field", run_fields())
@pytest.mark.parametrize("op", ["eq", "neq", "gt", "gte", "lt", "lte", "in"])
def test_qy01_a_wrong_typed_value_names_the_field_and_never_echoes_the_value(
    stack: Stack, field: str, op: str
) -> None:
    tenant = stack.tenants[0]
    kind = FIELD_KINDS[field]
    secret = "canary" + uid().replace("-", "")
    right = query(stack, tenant, filter_of(op, field, RIGHT_VALUES[kind]))
    allowed = op in ("eq", "neq", "in") or kind in ORDERED
    assert right.status_code == (200 if allowed else 400), (field, op, right.text[:200])
    if not allowed:
        assert names(right, field), right.text[:200]
    nulls = [None] if op in ("gt", "gte", "lt", "lte") else []
    for value in [*wrong_scalars(kind, secret), *nulls]:
        answer = query(stack, tenant, filter_of(op, field, value))
        assert answer.status_code == 400, (field, op, value)
        assert secret not in answer.text, (field, op)
        assert names(answer, field), (field, op, answer.text[:200])
    for value in ([secret], {"nested": secret}):
        answer = query(stack, tenant, filter_of(op, field, value))
        assert answer.status_code == 400, (field, op, value)
        assert secret not in answer.text, (field, op)
        assert names(answer, field), (field, op, answer.text[:200])


@pytest.mark.parametrize("value", [["x"], {"nested": "x"}], ids=["list", "object"])
def test_qy01_a_list_or_object_value_names_the_field(stack: Stack, value: object) -> None:
    answer = query(stack, stack.tenants[0], filter_of("eq", "total_tokens", value))
    assert answer.status_code == 400
    assert names(answer, "total_tokens"), answer.text[:200]


@pytest.mark.parametrize(
    "run_filter",
    [
        {"op": "in", "field": "total_tokens", "values": [["x"]]},
        {"op": "in", "field": "total_tokens", "values": [{"nested": "x"}]},
        {"op": "in", "field": "total_tokens", "values": {"nested": "x"}},
    ],
    ids=["list-among-values", "object-among-values", "object-for-values"],
)
def test_qy01_a_list_or_object_in_the_values_of_in_names_the_field(
    stack: Stack, run_filter: dict[str, object]
) -> None:
    answer = query(stack, stack.tenants[0], run_filter)
    assert answer.status_code == 400
    assert names(answer, "total_tokens"), answer.text[:200]


@pytest.mark.parametrize(
    ("field", "run_filter"),
    [
        ("model", '{"op": "eq", "field": "model", "value": 1e999}'),
        ("total_tokens", '{"op": "eq", "field": "total_tokens", "value": -1e999}'),
        ("total_tokens", '{"op": "eq", "field": "total_tokens", "value": [1e999]}'),
        ("model", '{"op": "in", "field": "model", "values": [1e999]}'),
        ("model", '{"op": "in", "field": "model", "values": [[1e999]]}'),
        ("model", '{"op": "in", "field": "model", "values": 1e999}'),
    ],
    ids=["text", "number", "in-a-list", "among-values", "in-a-list-among-values", "as-values"],
)
def test_qy01_a_number_beyond_range_names_the_field(
    stack: Stack, field: str, run_filter: str
) -> None:
    answer = query_text(stack, stack.tenants[0], run_filter)
    assert answer.status_code == 400
    assert names(answer, field), answer.text[:200]


@pytest.mark.parametrize(
    ("run_filter", "named"),
    [
        # serde_json refuses its own marker in raw text before the filter is read
        # (RUSTSEC-2026-0650), so only the field of the request is known.
        (filter_of("eq", "model", {"$serde_json::private::RawValue": '"canary"'}), "filter"),
        (filter_of("eq", "model", {"$serde_json::private::RawValue": "canary"}), "filter"),
        (filter_of("eq", "model", {"$serde_json::private::Number": "canary"}), "model"),
        (
            {
                "op": "in",
                "field": "model",
                "values": {"$serde_json::private::RawValue": '["canary"]'},
            },
            "filter",
        ),
    ],
    ids=["raw-text", "raw-junk", "number-junk", "raw-values"],
)
def test_qy01_an_object_spelling_a_private_serde_key_names_the_field(
    stack: Stack, run_filter: dict[str, object], named: str
) -> None:
    answer = query(stack, stack.tenants[0], run_filter)
    assert answer.status_code == 400
    assert "canary" not in answer.text
    assert names(answer, named), answer.text[:200]
    assert answer.json()["error"]["details"]["field"] == "filter"


def test_qy01_an_object_spelling_the_private_number_key_is_refused(stack: Stack) -> None:
    value = {"$serde_json::private::Number": "5"}
    answer = query(stack, stack.tenants[0], filter_of("eq", "total_tokens", value))
    assert answer.status_code == 400
    assert names(answer, "total_tokens"), answer.text[:200]
    assert "serde_json" not in answer.text


@pytest.mark.parametrize("wrapper", ["and", "or", "not"])
def test_qy01_a_wrong_value_is_found_inside_a_composite(stack: Stack, wrapper: str) -> None:
    inner = filter_of("eq", "is_root", 12345)
    body = (
        {"op": "not", "filter": inner} if wrapper == "not" else {"op": wrapper, "filters": [inner]}
    )
    answer = query(stack, stack.tenants[0], body)
    assert answer.status_code == 400
    assert names(answer, "is_root"), answer.text[:200]


@pytest.mark.parametrize("op", ["exists", "not_exists"])
@pytest.mark.parametrize("field", run_fields())
def test_qy01_exists_takes_every_field_and_no_other_name(stack: Stack, field: str, op: str) -> None:
    tenant = stack.tenants[0]
    assert query(stack, tenant, {"op": op, "field": field}).status_code == 200
    secret = "canary" + uid().replace("-", "")
    answer = query(stack, tenant, {"op": op, "field": secret})
    assert answer.status_code == 400
    assert secret not in answer.text


@pytest.mark.parametrize(
    "fields",
    [
        {"op": "has_tag", "tag": 12345},
        {"op": "metadata", "key": 12345},
        {"op": "metadata", "key": "k", "value": 12345},
        {"op": "feedback", "key": 12345},
        {"op": "feedback", "key": "k", "score_op": "eq", "score": "SECRET"},
        {"op": "feedback", "key": "k", "value_op": "eq", "value": ["SECRET"]},
        {"op": "search", "query": 12345},
    ],
    ids=["tag", "metadata-key", "metadata-value", "feedback-key", "score", "feedback", "search"],
)
def test_qy01_the_ops_without_a_run_field_refuse_a_wrong_type(
    stack: Stack, fields: dict[str, object]
) -> None:
    secret = "canary" + uid().replace("-", "")
    body = json.loads(json.dumps(fields).replace("SECRET", secret))
    answer = query(stack, stack.tenants[0], body)
    assert answer.status_code == 400
    assert secret not in answer.text
