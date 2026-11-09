"""OFF-022/023/024: real CLI replay preserves SDK/HTTP events and refuses reuse."""

from __future__ import annotations

import datetime as dt
import gzip
import hashlib
import json
import os
import re
import subprocess
import uuid
from pathlib import Path
from typing import Any

import httpx
import pytest
import zstandard
from opentelemetry.exporter.otlp.json.http.trace_exporter import OTLPSpanExporter as JsonExporter
from opentelemetry.exporter.otlp.proto.grpc.trace_exporter import OTLPSpanExporter as GrpcExporter
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter as HttpExporter

from orrery_e2e import otlp
from orrery_e2e.acceptance import clickhouse_auth, clickhouse_url, server

pytestmark = pytest.mark.e2e


def _query(database: str, query: str) -> dict[str, Any]:
    __tracebackhide__ = True
    response = httpx.post(
        clickhouse_url(),
        params={"database": database},
        content=query,
        auth=clickhouse_auth(),
        timeout=30,
    )
    response.raise_for_status()
    return dict(response.json()) if response.content else {}


def _rows(database: str, requests: list[str]) -> list[Any]:
    selected = ",".join("'" + str(uuid.UUID(value)) + "'" for value in requests)
    return list(
        _query(
            database,
            f"SELECT * FROM run_events WHERE request_id IN ({selected}) "
            "ORDER BY event_id, seq FORMAT JSON",
        )["data"]
    )


def _replay(
    blobs: Path, database: str, workspace: str, *, allow: bool = False
) -> subprocess.CompletedProcess[str]:
    root = Path(__file__).resolve().parents[3]
    return subprocess.run(
        [
            str(root / "target/debug/orrery"),
            "--blob-url",
            blobs.as_uri(),
            "--clickhouse-database",
            database,
            "replay",
            "--workspace",
            workspace,
            *(["--allow-existing"] if allow else []),
        ],
        cwd=root,
        env=os.environ,
        capture_output=True,
        text=True,
        timeout=60,
    )


_REPLAY_KEY = re.compile(r"(?<=:)replays/[0-9a-f-]{36}/(?=payloads/)")


def _live_refs(rows: list[Any]) -> list[Any]:
    """The rows with each payload pointer back on its live key.

    A replay into fresh tables owns its offloaded payloads under
    `replays/{replay_id}/` (docs/contracts/data-model.md); only that prefix may
    differ from the source rows.
    """
    return [
        {
            column: _REPLAY_KEY.sub("", value, count=1)
            if column.endswith("_ref") and isinstance(value, str)
            else value
            for column, value in row.items()
        }
        for row in rows
    ]


def _digest(blobs: Path) -> dict[str, str]:
    return {
        str(path.relative_to(blobs)): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in blobs.glob("archive/**/*.zst")
    }


def test_acceptance_replay_cli_rebuilds_protocols_and_refuses_existing_workspace(
    orrery_endpoint: str,
    tmp_path: Path,
) -> None:
    assert httpx.get(f"{orrery_endpoint}/healthz").text == "ok"
    source_dir = tmp_path / "source"
    source_dir.mkdir()
    source_database = os.environ.get("ORRERY_CLICKHOUSE_DATABASE", "orrery")
    target_database = "orrery_it_" + uuid.uuid4().hex
    assert re.fullmatch(r"orrery_it_[0-9a-f]{32}", target_database)
    ids = []
    start = (dt.datetime.now(dt.UTC) - dt.timedelta(seconds=5)).isoformat()
    end = (dt.datetime.now(dt.UTC) - dt.timedelta(seconds=1)).isoformat()
    with (
        server(source_dir) as original,
        httpx.Client(base_url=original.endpoint, timeout=30) as http,
    ):
        for protocol in ["batch", "single", "plain", "gzip", "zstd"]:
            run = str(uuid.uuid4())
            ids.append(run)
            body = {
                "id": run,
                "name": protocol,
                "run_type": "llm",
                "start_time": start,
                "end_time": end,
                "inputs": {"protocol": protocol},
                "outputs": {"text": "x" * 70000 if protocol == "zstd" else "OK"},
                "extra": {
                    "metadata": {"ls_model_name": "acceptance"},
                    "usage_metadata": {"input_tokens": 2, "output_tokens": 1, "total_tokens": 3},
                },
            }
            if protocol == "batch":
                response = http.post("/langsmith/runs/batch", json={"post": [body]})
            elif protocol == "single":
                body.pop("end_time")
                response = http.post("/langsmith/runs", json=body)
            else:
                raw = (
                    f'--replay\r\nContent-Disposition: form-data; name="post.{run}"\r\n'
                    "Content-Type: application/json\r\n\r\n"
                ).encode()
                raw += json.dumps(body).encode() + b"\r\n--replay--\r\n"
                headers = {"content-type": "multipart/form-data; boundary=replay"}
                if protocol == "gzip":
                    raw = gzip.compress(raw)
                    headers["content-encoding"] = "gzip"
                elif protocol == "zstd":
                    raw = zstandard.ZstdCompressor().compress(raw)
                    headers["content-encoding"] = "zstd"
                response = http.post("/langsmith/runs/multipart", content=raw, headers=headers)
            assert response.status_code == 202
            assert response.json() == {}
            if protocol == "single":
                patched = http.patch(
                    f"/langsmith/runs/{run}", json={"end_time": end, "outputs": {"patched": True}}
                )
                assert patched.status_code == 202
                assert patched.json() == {}
                duplicate = http.post("/langsmith/runs", json=body)
                assert duplicate.status_code == 409
                assert isinstance(duplicate.json()["detail"], str)
        for transport in ["json", "protobuf", "grpc"]:
            if transport == "json":
                exporter = JsonExporter(endpoint=f"{original.endpoint}/v1/traces")
            elif transport == "protobuf":
                exporter = HttpExporter(endpoint=f"{original.endpoint}/v1/traces")
            else:
                exporter = GrpcExporter(endpoint="http://127.0.0.1:42105", insecure=True)
            provider, memory = otlp.provider(exporter, "replay-cli")
            with provider.get_tracer("acceptance").start_as_current_span(transport) as span:
                span.set_attribute("gen_ai.operation.name", "chat")
                span.set_attribute("gen_ai.usage.input_tokens", 2)
                span.set_attribute("gen_ai.usage.output_tokens", 1)
            assert provider.force_flush()
            [finished] = memory.get_finished_spans()
            ids.append(str(otlp.span_run_id(finished)))
            # A second export is deliberately not made: one record per transport.
            provider.shutdown()
        details = {run: http.get(f"/api/v1/runs/{run}").json() for run in ids}
        assert all(detail["id"] == run for run, detail in details.items())
        assert all(detail["status"] == "success" for detail in details.values())
        archive = original.archive()
        assert len(archive) == 10
        assert len({envelope["protocol"] for envelope, _ in archive}) == 7
        workspace = archive[0][0]["workspace_id"]
        requests = [envelope["request_id"] for envelope, _ in archive]
        rows = _rows(source_database, requests)
        assert len(rows) == 9
        fingerprints = _digest(original.blobs)
    try:
        replayed = _replay(original.blobs, target_database, workspace)
        assert replayed.returncode == 0
        report = json.loads(replayed.stdout)
        assert report["database"] == target_database
        counts = report["workspaces"][workspace]
        assert counts["records"] == 10
        assert counts["written"] == 9
        assert counts["duplicates"] == 1
        assert counts["skipped"] == {}
        assert counts["failed"] == {}
        assert counts["segments"] == len(fingerprints)
        replayed_rows = _rows(target_database, requests)
        assert _live_refs(replayed_rows) == rows
        assert any(
            isinstance(value, str) and _REPLAY_KEY.search(value)
            for row in replayed_rows
            for column, value in row.items()
            if column.endswith("_ref")
        )
        assert _digest(original.blobs) == fingerprints
        refused = _replay(original.blobs, target_database, workspace)
        assert refused.returncode != 0
        assert "already holds events" in refused.stderr
        assert _rows(target_database, requests) == replayed_rows
        assert _digest(original.blobs) == fingerprints
        absent_workspace = str(uuid.uuid4())
        scoped = _replay(original.blobs, target_database, absent_workspace)
        assert scoped.returncode == 0
        assert json.loads(scoped.stdout)["workspaces"][absent_workspace] == {
            "segments": 0,
            "records": 0,
            "written": 0,
            "duplicates": 0,
            "skipped": {},
            "failed": {},
        }
        assert _rows(target_database, requests) == replayed_rows
        assert _digest(original.blobs) == fingerprints
        target_dir = tmp_path / "target"
        target_dir.mkdir()
        with (
            server(
                target_dir,
                blob_root=original.blobs,
                extra_args=("--clickhouse-database", target_database),
            ) as rebuilt,
            httpx.Client(base_url=rebuilt.endpoint, timeout=30) as http,
        ):
            for run, expected in details.items():
                actual = http.get(f"/api/v1/runs/{run}")
                assert actual.status_code == 200
                assert actual.json() == expected
        permitted = _replay(original.blobs, target_database, workspace, allow=True)
        assert permitted.returncode == 0
        assert json.loads(permitted.stdout)["workspaces"][workspace]["failed"] == {}
        assert _digest(original.blobs) == fingerprints
    finally:
        _query("default", f"DROP DATABASE IF EXISTS {target_database}")
