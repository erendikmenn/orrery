"""The golden corpus a drill writes before it upgrades or backs up a deployment.

Real producers only: the pinned LangSmith SDK (traceable trees with usage, manual
create/update, a payload over the offload threshold, attachments, feedback,
datasets with versions and tags, and `evaluate()` with a deterministic target and a
code evaluator), the three OpenTelemetry exporters with GenAI attributes, orrery's
own API for annotation queues and a provider credential, and a slice of
`orrery-loadgen` single creates. Every step records its outcome; a step an older
binary does not serve is recorded as unsupported, never as a pass. No model is
called and no provider key is read.
"""

from __future__ import annotations

import json
import subprocess
import time
import uuid
import zlib
from collections.abc import Callable
from pathlib import Path
from typing import Any

# The SDK resolves `Attachment` annotations through this module's globals.
from langsmith.schemas import Attachment

from .lane import ROOT, base_env
from .orrery import Process, request

#: Over the 64 KiB inline limit, so the value is offloaded to the blob store.
LARGE_INPUT_BYTES = 70 * 1024


def _client(endpoint: str) -> Any:
    from langsmith import Client

    # Local mode: no key (a key local mode does not know is refused).
    return Client(api_url=f"{endpoint}/langsmith", api_key=None, auto_batch_tracing=True)


def _step(results: dict[str, Any], name: str, action: Callable[[], Any]) -> Any:
    started = time.monotonic()
    try:
        value = action()
        results[name] = {"ok": True, "seconds": round(time.monotonic() - started, 3)}
        return value
    except Exception as error:  # an older binary may lack the surface
        status = getattr(error, "status_code", None) or getattr(error, "status", None)
        results[name] = {
            "ok": False,
            "error": type(error).__name__,
            "status": status,
            "seconds": round(time.monotonic() - started, 3),
        }
        return None


def sdk_traces(endpoint: str, tag: str) -> dict[str, Any]:
    from langsmith import traceable, tracing_context

    client = _client(endpoint)
    project = f"golden-{tag}-sdk"
    ids: list[str] = []

    @traceable(run_type="llm", name="model")
    def model(prompt: str) -> dict[str, Any]:
        return {
            "choices": [{"message": {"role": "assistant", "content": prompt.upper()}}],
            "usage_metadata": {"input_tokens": 11, "output_tokens": 7, "total_tokens": 18},
        }

    @traceable(run_type="tool", name="lookup")
    def lookup(query: str) -> list[str]:
        return [query, query[::-1]]

    @traceable(run_type="chain", name="agent")
    def agent(question: str, index: int) -> str:
        found = lookup(question)
        answer = model(" ".join(found))
        return str(answer["choices"][0]["message"]["content"])

    with tracing_context(client=client, project_name=project, enabled=True):
        for index in range(3):
            run_id = uuid.uuid4()
            ids.append(str(run_id))
            agent(
                f"question {index} of {tag}",
                index,
                langsmith_extra={
                    "run_id": run_id,
                    "tags": ["golden", tag],
                    "metadata": {"drill": tag, "index": index, "ratio": 0.25},
                },
            )
        large_id = uuid.uuid4()
        ids.append(str(large_id))

        @traceable(run_type="chain", name="large")
        def large(text: str) -> int:
            return len(text)

        large("x" * LARGE_INPUT_BYTES, langsmith_extra={"run_id": large_id})
        attached_id = uuid.uuid4()
        ids.append(str(attached_id))

        @traceable(name="with-attachments", dangerously_allow_filesystem=False)
        def attached(**attachments: Attachment) -> str:
            return "attached"

        attached(
            **{
                "note": Attachment(mime_type="text/plain", data=b"golden attachment"),
                "blob": Attachment(
                    mime_type="application/octet-stream", data=bytes(range(256)) * 300
                ),
            },
            langsmith_extra={"run_id": attached_id},
        )
    client.flush()
    return {"project": project, "root_runs": ids}


def sdk_manual(endpoint: str, tag: str) -> dict[str, Any]:
    client = _client(endpoint)
    project = f"golden-{tag}-manual"
    parent, child = uuid.uuid4(), uuid.uuid4()
    client.create_run(
        name="parent", inputs={"q": "manual"}, run_type="chain", project_name=project, id=parent
    )
    client.create_run(
        name="child",
        inputs={"q": "child"},
        run_type="retriever",
        project_name=project,
        id=child,
        parent_run_id=parent,
    )
    client.update_run(child, outputs={"documents": ["a", "b"]}, end_time=_now())
    client.update_run(parent, outputs={"answer": 42}, end_time=_now(), error=None)
    client.flush()
    return {"project": project, "runs": [str(parent), str(child)]}


def _now() -> Any:
    import datetime

    return datetime.datetime.now(datetime.UTC)


def feedback(endpoint: str, runs: list[str]) -> list[str]:
    client = _client(endpoint)
    ids = []
    for index, run in enumerate(runs):
        fid = uuid.uuid4()
        client.create_feedback(
            run_id=run,
            key="correctness",
            score=index % 2,
            comment=f"golden {index}",
            feedback_id=fid,
        )
        ids.append(str(fid))
    client.create_feedback(run_id=runs[0], key="label", value="good", feedback_id=uuid.uuid4())
    return ids


def datasets(endpoint: str, tag: str) -> dict[str, Any]:
    client = _client(endpoint)
    dataset = client.create_dataset(f"golden-{tag}-dataset", description="drill corpus")
    examples = client.create_examples(
        dataset_id=dataset.id,
        examples=[
            {
                "inputs": {"q": f"q{i}"},
                "outputs": {"a": f"a{i}"},
                "metadata": {"i": i},
                "split": "test" if i % 2 else "train",
            }
            for i in range(6)
        ],
    )
    example_ids = [str(e) for e in getattr(examples, "example_ids", None) or []]
    if not example_ids:
        example_ids = [str(e.id) for e in client.list_examples(dataset_id=dataset.id)]
    client.update_example(example_ids[0], outputs={"a": "a0, revised"})
    latest = max(v.as_of for v in client.list_dataset_versions(dataset_id=dataset.id))
    client.update_dataset_tag(dataset_id=dataset.id, as_of=latest, tag="golden")
    return {"dataset": str(dataset.id), "name": dataset.name, "examples": example_ids}


def evaluate(endpoint: str, dataset_name: str, tag: str) -> dict[str, Any]:
    client = _client(endpoint)

    def target(inputs: dict[str, Any]) -> dict[str, Any]:
        return {"a": str(inputs["q"]).replace("q", "a")}

    def exact(outputs: dict[str, Any], reference_outputs: dict[str, Any]) -> dict[str, Any]:
        return {"key": "exact", "score": int(outputs.get("a") == reference_outputs.get("a"))}

    result = client.evaluate(
        target,
        data=dataset_name,
        evaluators=[exact],
        experiment_prefix=f"golden-{tag}",
        max_concurrency=0,
        blocking=True,
    )
    client.flush()
    return {"experiment": result.experiment_name}


def otlp(endpoint: str, grpc_port: int, tag: str) -> dict[str, Any]:
    from opentelemetry.exporter.otlp.json.http.trace_exporter import (
        OTLPSpanExporter as JsonExporter,
    )
    from opentelemetry.exporter.otlp.proto.grpc.trace_exporter import (
        OTLPSpanExporter as GrpcExporter,
    )
    from opentelemetry.exporter.otlp.proto.http.trace_exporter import (
        OTLPSpanExporter as ProtoExporter,
    )
    from opentelemetry.sdk.resources import Resource
    from opentelemetry.sdk.trace import TracerProvider
    from opentelemetry.sdk.trace.export import SimpleSpanProcessor

    exporters: dict[str, Callable[[str], Any]] = {
        "http-proto": lambda p: ProtoExporter(
            endpoint=f"{endpoint}/v1/traces", headers={"Langsmith-Project": p}
        ),
        "http-json": lambda p: JsonExporter(
            endpoint=f"{endpoint}/v1/traces", headers={"Langsmith-Project": p}
        ),
        "grpc": lambda p: GrpcExporter(
            endpoint=f"127.0.0.1:{grpc_port}", insecure=True, headers=(("langsmith-project", p),)
        ),
    }
    traces = {}
    for name, make in exporters.items():
        project = f"golden-{tag}-otlp-{name}"
        provider = TracerProvider(resource=Resource.create({"service.name": f"golden-{name}"}))
        provider.add_span_processor(SimpleSpanProcessor(make(project)))
        tracer = provider.get_tracer("orrery.drills")
        with tracer.start_as_current_span("invoke_agent golden") as root:
            root.set_attribute("gen_ai.operation.name", "invoke_agent")
            root.set_attribute("input.value", json.dumps({"q": name}))
            with tracer.start_as_current_span("chat gpt-golden") as span:
                span.set_attribute("gen_ai.operation.name", "chat")
                span.set_attribute("gen_ai.system", "openai")
                span.set_attribute("gen_ai.request.model", "gpt-golden")
                span.set_attribute("gen_ai.usage.input_tokens", 13)
                span.set_attribute("gen_ai.usage.output_tokens", 5)
                span.set_attribute("gen_ai.prompt.0.role", "user")
                span.set_attribute("gen_ai.prompt.0.content", f"hello {name}")
                span.set_attribute("gen_ai.completion.0.role", "assistant")
                span.set_attribute("gen_ai.completion.0.content", f"hi {name}")
            traces[name] = format(root.get_span_context().trace_id, "032x")
        provider.shutdown()
    return {"traces": traces}


def api_objects(port: int, tag: str, root_run: str | None) -> dict[str, Any]:
    out: dict[str, Any] = {}
    status, queue = request(
        port,
        "/api/v1/annotation-queues",
        method="POST",
        body={"name": f"golden-{tag}-queue", "description": "drill"},
    )
    out["queue_status"] = status
    if status in (200, 201) and root_run:
        out["queue"] = queue["id"]
        status, _ = request(
            port,
            f"/api/v1/annotation-queues/{queue['id']}/items",
            method="POST",
            body={"run_ids": [root_run]},
        )
        out["queue_item_status"] = status
    # A credential for the restore drills: synthetic key, loopback stub URL, never called.
    status, credential = request(
        port,
        "/api/v1/provider-credentials",
        method="POST",
        body={
            "name": f"golden-{tag}-credential",
            "base_url": "http://127.0.0.1:9/v1",
            "api_key": "sk-drill-" + uuid.uuid4().hex,
            "default_model": "gpt-golden",
        },
    )
    out["credential_status"] = status
    if status in (200, 201):
        out["credential"] = credential["id"]
    return out


def loadgen_timeout(requests: int) -> int:
    """Seconds a load of `requests` single creates may take: an hour, or 100 a second
    for more (a debug build takes about 180 a second, so B-03's million needs ~1.5 h)."""
    return max(3600, requests // 100)


def loadgen(endpoint: str, tag: str, requests: int, ledger: Path, seed: int = 1) -> dict[str, Any]:
    binary = ROOT / "target/debug/orrery-loadgen"
    if not binary.exists():
        subprocess.run(
            [
                "cargo",
                "build",
                "--manifest-path",
                "harness/Cargo.toml",
                "--locked",
                "-p",
                "orrery-loadgen",
                "--target-dir",
                "target",
            ],
            cwd=ROOT,
            env={**base_env(), "CARGO_INCREMENTAL": "0", "CARGO_PROFILE_DEV_DEBUG": "0"},
            check=True,
            capture_output=True,
            timeout=1800,
        )
    result = subprocess.run(
        [
            str(binary),
            "--endpoint",
            endpoint,
            "--kind",
            "single",
            "--seed",
            str(seed),
            "--requests",
            str(requests),
            "--concurrency",
            "16",
            "--project",
            f"golden-{tag}-load",
            "--ledger",
            str(ledger),
        ],
        cwd=ROOT,
        env=base_env(),
        capture_output=True,
        text=True,
        timeout=loadgen_timeout(requests),
        check=False,
    )
    if result.returncode:
        raise RuntimeError(f"loadgen exited {result.returncode}")
    summary: dict[str, Any] = json.loads(result.stdout)
    return summary


def write(
    process: Process, tag: str, out: Path, *, load_requests: int = 0, ingest_only: bool = False
) -> dict[str, Any]:
    """Writes the whole corpus through `process`; returns what each step did.

    `ingest_only` keeps to what an `ingest` role serves (runs and spans): datasets,
    feedback reads, experiments and the management API belong to the `api` role.
    """
    steps: dict[str, Any] = {}
    manifest: dict[str, Any] = {"tag": tag, "steps": steps}
    sdk = _step(steps, "sdk_traces", lambda: sdk_traces(process.endpoint, tag))
    manual = _step(steps, "sdk_manual", lambda: sdk_manual(process.endpoint, tag))
    roots = (sdk or {}).get("root_runs", []) + (manual or {}).get("runs", [])
    manifest["sdk"], manifest["manual"] = sdk, manual
    if ingest_only:
        manifest["otlp"] = _step(
            steps, "otlp", lambda: otlp(process.endpoint, process.grpc_port, tag)
        )
        return manifest
    if roots:
        manifest["feedback"] = _step(steps, "feedback", lambda: feedback(process.endpoint, roots))
    data = _step(steps, "datasets", lambda: datasets(process.endpoint, tag))
    manifest["datasets"] = data
    if data:
        manifest["evaluate"] = _step(
            steps, "evaluate", lambda: evaluate(process.endpoint, data["name"], tag)
        )
    manifest["otlp"] = _step(steps, "otlp", lambda: otlp(process.endpoint, process.grpc_port, tag))
    manifest["api"] = _step(
        steps, "api_objects", lambda: api_objects(process.port, tag, roots[0] if roots else None)
    )
    if load_requests:
        manifest["load"] = _step(
            steps,
            "loadgen",
            lambda: loadgen(
                process.endpoint,
                tag,
                load_requests,
                out / f"ledger-{tag}.jsonl",
                seed=zlib.crc32(tag.encode()) + 1,
            ),
        )
    return manifest
