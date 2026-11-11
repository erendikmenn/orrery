"""The compat OTLP cell: one OpenTelemetry SDK version and exporter against orrery.

    python otlp_suite.py --endpoint http://127.0.0.1:<port> --grpc 127.0.0.1:<port> \
        --exporter http-proto|grpc|http-json --out result.json

A GenAI span tree (an agent span over a chat span with model, usage and messages)
is exported to orrery; the read back through `/api/v1` must show both runs in the
project the `Langsmith-Project` header named, the chat span as a model run with
its usage and model, and the tree's parent link.
"""

from __future__ import annotations

import argparse
import json
import sys
import time
import urllib.request
import uuid
from typing import Any

from opentelemetry import version as otel_version
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor


def api(endpoint: str, method: str, path: str, body: Any = None) -> Any:
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(
        f"{endpoint}/api/v1{path}",
        data=data,
        method=method,
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.loads(response.read())


def exporter(kind: str, endpoint: str, grpc: str, project: str) -> Any:
    if kind == "http-proto":
        from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter

        return OTLPSpanExporter(
            endpoint=f"{endpoint}/v1/traces", headers={"Langsmith-Project": project}
        )
    if kind == "grpc":
        from opentelemetry.exporter.otlp.proto.grpc.trace_exporter import OTLPSpanExporter as G

        return G(endpoint=grpc, insecure=True, headers=(("langsmith-project", project),))
    from opentelemetry.exporter.otlp.json.http.trace_exporter import OTLPSpanExporter as J

    return J(endpoint=f"{endpoint}/v1/traces", headers={"Langsmith-Project": project})


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--endpoint", required=True)
    parser.add_argument("--grpc", required=True)
    parser.add_argument("--exporter", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    project = f"compat-otlp-{args.exporter}-{uuid.uuid4().hex[:8]}"
    result: dict[str, Any] = {
        "sdk": "opentelemetry-sdk",
        "version": otel_version.__version__,
        "exporter": args.exporter,
        "python": sys.version.split()[0],
    }
    try:
        provider = TracerProvider(resource=Resource.create({"service.name": "compat"}))
        provider.add_span_processor(
            SimpleSpanProcessor(exporter(args.exporter, args.endpoint, args.grpc, project))
        )
        tracer = provider.get_tracer("orrery.compat")
        with tracer.start_as_current_span("invoke_agent compat") as root:
            root.set_attribute("gen_ai.operation.name", "invoke_agent")
            with tracer.start_as_current_span("chat gpt-compat") as span:
                for key, value in {
                    "gen_ai.operation.name": "chat",
                    "gen_ai.system": "openai",
                    "gen_ai.request.model": "gpt-compat",
                    "gen_ai.response.model": "gpt-compat",
                    "gen_ai.usage.input_tokens": 13,
                    "gen_ai.usage.output_tokens": 5,
                    "gen_ai.prompt.0.role": "user",
                    "gen_ai.prompt.0.content": "hello",
                    "gen_ai.completion.0.role": "assistant",
                    "gen_ai.completion.0.content": "hi",
                }.items():
                    span.set_attribute(key, value)
        provider.shutdown()
        deadline = time.monotonic() + 30
        runs: list[dict[str, Any]] = []
        while time.monotonic() < deadline and len(runs) < 2:
            projects = [
                p for p in api(args.endpoint, "GET", "/projects")["items"] if p["name"] == project
            ]
            if projects:
                runs = api(
                    args.endpoint,
                    "POST",
                    "/runs/query",
                    {
                        "project_ids": [projects[0]["id"]],
                        "limit": 10,
                        "time_range": {
                            "from": "2000-01-01T00:00:00Z",
                            "to": "2100-01-01T00:00:00Z",
                        },
                    },
                )["items"]
            time.sleep(0.5)
        assert len(runs) == 2, f"{len(runs)} runs in {project}"
        by_name = {r["name"]: r for r in runs}
        chat = api(args.endpoint, "GET", f"/runs/{by_name['chat gpt-compat']['id']}")
        agent = by_name["invoke_agent compat"]
        assert chat["run_type"] == "llm", chat["run_type"]
        assert chat["parent_run_id"] == agent["id"], (chat["parent_run_id"], agent["id"])
        usage = (chat.get("prompt_tokens"), chat.get("completion_tokens"))
        assert usage == (13, 5), usage
        result["status"] = "passed"
    except Exception as error:
        result["status"] = "failed"
        result["error"] = f"{type(error).__name__}: {error}"[:600]
    with open(args.out, "w") as handle:
        json.dump(result, handle, indent=2, sort_keys=True)
    return 0 if result["status"] == "passed" else 1


if __name__ == "__main__":
    sys.exit(main())
