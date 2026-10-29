"""LIM-012/014..018: retained data and truncation boundaries on HTTP surfaces."""

from __future__ import annotations

import json
import time
from typing import Any

import pytest
import zstandard

from security.stack import Stack, uid
from security.test_limits import run_body


def canonical(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), sort_keys=True)


@pytest.mark.parametrize("field", ["inputs", "outputs", "error", "events", "extra", "serialized"])
def test_lim014_015_all_langsmith_payload_fields(stack: Stack, field: str) -> None:
    tenant = stack.tenants[0]
    for size in (65536, 65537):
        body = run_body()
        value: Any = "" if field == "error" else [] if field == "events" else {"text": ""}
        overhead = len(canonical(value))
        if field == "events":
            value = ["a" * (size - 4)]
        elif field == "error":
            value = "a" * (size - overhead)
        else:
            value["text"] = "a" * (size - overhead)
        text = canonical(value)
        assert len(text.encode()) == size
        body[field] = value
        response = stack.request(tenant, "POST", "/langsmith/runs", body=body)
        assert response.status_code == 202
        read = stack.request(tenant, "GET", f"/api/v1/runs/{body['id']}")
        assert read.status_code == 200
        payload = read.json()[field]
        assert payload["offloaded"] is (size == 65537)
        if size == 65536:
            assert payload["value"] == value
        else:
            assert payload["size_bytes"] == size
            assert payload["preview"] == text[:8192]
        full = stack.request(tenant, "GET", f"/api/v1/runs/{body['id']}/payloads/{field}")
        assert full.status_code == 200
        assert full.json() == value


@pytest.mark.parametrize("field", ["inputs", "outputs"])
def test_lim014_example_payload_threshold(stack: Stack, field: str) -> None:
    tenant = stack.tenants[0]
    for size in (65536, 65537):
        value = {"text": "a" * (size - 11)}
        assert len(canonical(value)) == size
        body = {"dataset_id": tenant.ids["dataset_id"], "inputs": {}, field: value}
        response = stack.request(tenant, "POST", "/langsmith/examples", body=body)
        assert response.status_code == 200
        identifier = response.json()["id"]
        read = stack.request(tenant, "GET", "/langsmith/examples/" + identifier)
        assert read.json()[field] == value
        rows = stack.sql(
            f"SELECT to_jsonb(e) FROM example_revisions e WHERE example_id='{identifier}' "
            "ORDER BY version_from DESC LIMIT 1"
        )
        # Read both the public value and the independently stored offload pointer.
        pointer_fields = [key for key in rows if key == field + "_ref"]
        assert pointer_fields, "example storage oracle must name the pointer field"
        assert any(rows[key] is not None for key in pointer_fields) is (size == 65537)


def otlp(attributes: dict[str, str]) -> dict[str, Any]:
    now = time.time_ns() - 1000000000
    return {
        "resourceSpans": [
            {
                "scopeSpans": [
                    {
                        "spans": [
                            {
                                "traceId": uid().replace("-", ""),
                                "spanId": uid().replace("-", "")[:16],
                                "name": "security-limit-otlp",
                                "kind": 1,
                                "startTimeUnixNano": str(now),
                                "endTimeUnixNano": str(now + 1000),
                                "attributes": [
                                    {"key": key, "value": {"stringValue": value}}
                                    for key, value in attributes.items()
                                ],
                            }
                        ]
                    }
                ]
            }
        ]
    }


def test_lim017_metadata_index_and_thread_fallback_leave_full_payload(stack: Stack) -> None:
    tenant = stack.tenants[0]
    for size in (1024, 1025):
        body = run_body()
        body["extra"] = {
            "metadata": {"thread_id": "a" * size, "session_id": "fallback", "value": "b" * size}
        }
        assert stack.request(tenant, "POST", "/langsmith/runs", body=body).status_code == 202
        read = stack.request(tenant, "GET", f"/api/v1/runs/{body['id']}").json()
        assert read["thread_id"] == ("a" * size if size == 1024 else "fallback")
        assert read["extra"]["value"] == body["extra"]
        [stored] = stack.ch(
            f"SELECT metadata FROM run_events WHERE run_id='{body['id']}' FORMAT JSONEachRow"
        )
        assert len(stored["metadata"]["value"].encode()) == 1024


def test_lim018_otlp_attribute_truncation_preserves_raw_archive(stack: Stack) -> None:
    tenant = stack.tenants[0]
    for size in (8192, 8193):
        text = uid() + "a" * (size - 36)
        body = otlp({"security.raw": text})
        before = set(stack.blobs.rglob("*"))
        response = stack.request(tenant, "POST", "/v1/traces", body=body)
        assert response.status_code == 200
        assert not response.json().get("partialSuccess", {}).get("rejectedSpans", 0)
        [row] = stack.ch(
            "SELECT run_id, attributes FROM run_events WHERE "
            f"JSONExtractString(attributes, 'span', 'security.raw')='{text[:8192]}' "
            "FORMAT JSONEachRow"
        )
        attributes = json.loads(row["attributes"])
        assert attributes["span"]["security.raw"] == text[:8192]
        assert ("security.raw" in canonical(attributes.get("truncated", []))) is (size == 8193)
        raw = []
        for path in set(stack.blobs.rglob("*")) - before:
            if path.is_file():
                data = path.read_bytes()
                if data.startswith(b"\x28\xb5\x2f\xfd"):
                    with zstandard.ZstdDecompressor().stream_reader(data) as reader:
                        raw.append(reader.read())
        assert any(text.encode() in segment for segment in raw)


@pytest.mark.parametrize(
    "surface", ["single", "batch", "sessions", "otlp-header", "otlp-attribute"]
)
def test_lim012_project_name_boundaries(stack: Stack, surface: str) -> None:
    tenant = stack.tenants[0]
    for name in (uid() + "a" * 988, uid() + "a" * 989, "bad\x00project"):
        accepted = len(name) == 1024
        before = stack.snapshot() if not accepted else None
        if surface == "sessions":
            response = stack.request(tenant, "POST", "/langsmith/sessions", body={"name": name})
            expected = 200 if accepted else 422
        elif surface.startswith("otlp"):
            body = otlp(
                {"langsmith.trace.session_name": name} if surface == "otlp-attribute" else {}
            )
            # NUL cannot be carried by an HTTP header; the attribute covers it.
            if surface == "otlp-header" and "\x00" in name:
                continue
            response = stack.request(
                tenant,
                "POST",
                "/v1/traces",
                body=body,
                headers={"Langsmith-Project": name} if surface == "otlp-header" else None,
            )
            expected = 400 if not accepted and surface == "otlp-header" else 200
            if surface == "otlp-attribute":
                assert int(
                    response.json().get("partialSuccess", {}).get("rejectedSpans", 0)
                ) == int(not accepted)
        else:
            body = run_body()
            body["session_name"] = name
            response = stack.request(
                tenant,
                "POST",
                "/langsmith/runs" + ("/batch" if surface == "batch" else ""),
                body={"post": [body]} if surface == "batch" else body,
            )
            expected = 202 if accepted or surface == "batch" else 422
            if not accepted:
                assert stack.request(tenant, "GET", "/api/v1/runs/" + body["id"]).status_code == 404
        assert response.status_code == expected, (
            surface,
            response.status_code,
            response.text[:200],
        )
        if before is not None and expected >= 400:
            assert before == stack.snapshot()
