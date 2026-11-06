"""LS-01, LS-02, LS-18 and LS-26: the SDK's traffic seen on the wire.

A recording forwarder sits between the SDK and orrery. It keeps what crossed
and can refuse the first multipart request, as an old LangSmith server would.
"""

from __future__ import annotations

import datetime
import os
import threading
import time
import uuid
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass, field
from email import message_from_bytes
from email.message import Message
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

import httpx
import langsmith
import pytest
import zstandard
from langsmith import traceable, tracing_context
from langsmith.schemas import Attachment

from orrery_e2e import api
from orrery_e2e import langsmith as ls
from orrery_e2e.acceptance import clickhouse_auth, clickhouse_url

pytestmark = [
    pytest.mark.e2e,
    pytest.mark.filterwarnings("ignore::DeprecationWarning"),
    pytest.mark.filterwarnings("ignore::UserWarning"),
]


@dataclass
class Exchange:
    method: str
    path: str
    status: int
    headers: dict[str, str]
    body: bytes


@dataclass
class Recording:
    refuse_multipart_once: bool = False
    exchanges: list[Exchange] = field(default_factory=list)

    def writes(self) -> list[Exchange]:
        return [e for e in self.exchanges if e.path.startswith("/langsmith/runs")]


def forward_port() -> int:
    return int(os.environ.get("ORRERY_E2E_PORT", "18484")) + 7


@contextmanager
def forwarder(
    target: str, *, refuse_multipart_once: bool = False
) -> Iterator[tuple[str, Recording]]:
    recording = Recording(refuse_multipart_once)
    lock = threading.Lock()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: object) -> None:
            pass

        def relay(self) -> None:
            size = int(self.headers.get("content-length") or 0)
            body = self.rfile.read(size) if size else b""
            headers = {k.lower(): v for k, v in self.headers.items()}
            with lock:
                refuse = recording.refuse_multipart_once and self.path.endswith("/runs/multipart")
                if refuse:
                    recording.refuse_multipart_once = False
            if refuse:
                status, content, kept = 404, b'{"detail":"Not Found"}', {}
            else:
                sent = {k: v for k, v in headers.items() if k not in ("host", "content-length")}
                answer = httpx.request(
                    self.command, target + self.path, content=body, headers=sent, timeout=60
                )
                status, content = answer.status_code, answer.content
                kept = {
                    name: answer.headers[name]
                    for name in ("content-type", "retry-after")
                    if name in answer.headers
                }
            with lock:
                recording.exchanges.append(Exchange(self.command, self.path, status, headers, body))
            self.send_response(status)
            for name, value in kept.items():
                self.send_header(name, value)
            self.send_header("content-length", str(len(content)))
            self.end_headers()
            self.wfile.write(content)

        do_GET = do_POST = do_PATCH = do_PUT = do_DELETE = relay

    server = ThreadingHTTPServer(("127.0.0.1", forward_port()), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{forward_port()}", recording
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def multipart_parts(exchange: Exchange) -> list[Message]:
    body = exchange.body
    if exchange.headers.get("content-encoding") == "zstd":
        with zstandard.ZstdDecompressor().stream_reader(body) as reader:
            body = reader.read()
    head = f"Content-Type: {exchange.headers['content-type']}\r\n\r\n".encode()
    return list(message_from_bytes(head + body).walk())[1:]


def part_names(exchange: Exchange) -> list[str]:
    names = []
    for part in multipart_parts(exchange):
        name = part.get_param("name", header="content-disposition")
        assert isinstance(name, str)
        names.append(name)
    return names


def compressed_client(url: str) -> langsmith.Client:
    """A client whose background thread has read /info and turned compression on."""
    client = langsmith.Client(api_url=f"{url}/langsmith", api_key=None)
    deadline = time.monotonic() + 10
    while client.compressed_traces is None:
        assert time.monotonic() < deadline, "the client never turned compression on"
        time.sleep(0.02)
    return client


def three_levels(client: langsmith.Client, project: str) -> uuid.UUID:
    @traceable(run_type="llm", name="leaf")
    def leaf(prompt: str) -> dict[str, Any]:
        usage = {"input_tokens": 3, "output_tokens": 2, "total_tokens": 5}
        return {"text": prompt, "usage_metadata": usage}

    # Only the leaf reports usage, so tokens on the root can only come from a rollup.
    @traceable(name="middle")
    def middle(prompt: str) -> dict[str, Any]:
        return {"text": leaf(prompt)["text"]}

    @traceable(name="root")
    def root(prompt: str) -> dict[str, Any]:
        return {"text": middle(prompt)["text"]}

    run_id = uuid.uuid4()
    with tracing_context(enabled=True, client=client, project_name=project):
        root("hello", langsmith_extra={"run_id": run_id})
    client.flush()
    return run_id


def stored_kinds(run_id: uuid.UUID) -> list[str]:
    """The event kinds of a run in `run_events`, in `seq` order."""
    __tracebackhide__ = True
    response = httpx.post(
        clickhouse_url(),
        params={
            "database": os.environ.get("ORRERY_CLICKHOUSE_DATABASE", "orrery"),
            "param_run": str(run_id),
        },
        content="SELECT kind FROM run_events WHERE run_id = {run:UUID} ORDER BY seq FORMAT JSON",
        auth=clickhouse_auth(),
        timeout=30,
    )
    response.raise_for_status()
    return [row["kind"] for row in response.json()["data"]]


def instant(value: str) -> datetime.datetime:
    """A time of either API: LangSmith reads leave out the zone, which is UTC."""
    parsed = datetime.datetime.fromisoformat(value)
    return parsed if parsed.tzinfo else parsed.replace(tzinfo=datetime.UTC)


def test_ls01_a_three_level_trace_travels_as_zstd_multipart_and_rolls_up(
    orrery_endpoint: str,
) -> None:
    project = ls.unique_project("ls01")
    with forwarder(orrery_endpoint) as (url, recording):
        root_id = three_levels(compressed_client(url), project)
    writes = [e for e in recording.writes() if e.path.endswith("/runs/multipart")]
    assert writes, [e.path for e in recording.exchanges]
    assert all(e.status == 202 for e in writes)
    assert {e.headers.get("content-encoding") for e in writes} == {"zstd"}
    # The SDK flushes half a second after its last operation, so one short trace
    # shares a frame: the post and the patch of one run in one request.
    together = {f"post.{root_id}", f"patch.{root_id}"}
    assert any(together <= set(part_names(e)) for e in writes), [part_names(e) for e in writes]
    assert stored_kinds(root_id) == ["start", "end"]
    run = api.get(orrery_endpoint, f"/runs/{root_id}")
    assert run["status"] == "success"
    assert run["end_time"] is not None
    assert run["total_tokens"] == 5
    trace = api.get(orrery_endpoint, f"/traces/{root_id}")
    assert sorted(item["name"] for item in trace["runs"]) == ["leaf", "middle", "root"]
    assert sorted(item["depth"] for item in trace["runs"]) == [0, 1, 2]
    compat = httpx.get(f"{orrery_endpoint}/langsmith/runs/{root_id}", timeout=30).json()
    [traced] = [item for item in trace["runs"] if item["id"] == str(root_id)]
    for read in (compat, traced):
        assert read["name"] == run["name"] == "root"
        assert read["status"] == run["status"]
        assert instant(read["start_time"]) == instant(run["start_time"])
        assert instant(read["end_time"]) == instant(run["end_time"])
        assert read["total_tokens"] == run["total_tokens"]


def test_ls02_a_refused_multipart_is_repeated_as_a_batch_and_nothing_is_lost(
    orrery_endpoint: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The compressed path has no fallback in this SDK: a 404 there is retried.
    monkeypatch.setenv("LANGSMITH_DISABLE_RUN_COMPRESSION", "true")
    langsmith.utils.get_env_var.cache_clear()
    project = ls.unique_project("ls02")
    with forwarder(orrery_endpoint, refuse_multipart_once=True) as (url, recording):
        client = langsmith.Client(api_url=f"{url}/langsmith", api_key=None)
        first = three_levels(client, project)
        second = three_levels(client, project)
    langsmith.utils.get_env_var.cache_clear()
    paths = [(e.method, e.path) for e in recording.writes()]
    multipart = ("POST", "/langsmith/runs/multipart")
    batch = ("POST", "/langsmith/runs/batch")
    # The refused operations are repeated as a batch. langsmith 0.14.13 sets
    # _multipart_disabled, but its running thread keeps the choice it read at
    # start, so "for the client's life" does not hold on the wire.
    assert paths[:2] == [multipart, batch]
    assert client._multipart_disabled is True
    for run_id in (first, second):
        assert api.get(orrery_endpoint, f"/runs/{run_id}")["status"] == "success"


def test_ls18_attachments_of_zero_bytes_to_nine_mib_read_back_exactly(
    auth_orrery: tuple[str, str, str],
) -> None:
    endpoint, key, _ = auth_orrery
    client = langsmith.Client(api_url=f"{endpoint}/langsmith", api_key=key)
    sizes = {"empty": 0, "under": int(7.9 * (1 << 20)), "over": 9 << 20}
    contents = {name: os.urandom(size) for name, size in sizes.items()}

    @traceable(name="with-attachments", dangerously_allow_filesystem=False)
    def attached(**attachments: Attachment) -> str:
        return "ok"

    run_id = uuid.uuid4()
    project = ls.unique_project("ls18")
    with tracing_context(enabled=True, client=client, project_name=project):
        attached(
            langsmith_extra={"run_id": run_id},
            **{
                name: Attachment(mime_type="application/octet-stream", data=data)
                for name, data in contents.items()
            },
        )
    client.flush()
    run = client.read_run(run_id)
    assert set(run.attachments) == set(sizes)
    for name, data in contents.items():
        assert run.attachments[name]["reader"].read() == data, name


def test_ls26_key_order_survives_or_is_recorded_and_the_value_is_equal(
    orrery_endpoint: str, record_property: Any
) -> None:
    client = ls.client(orrery_endpoint)
    run_id = uuid.uuid4()
    project = ls.unique_project("ls26")
    inputs = {"b": 1, "a": 2, "c": {"z": 1, "y": 2}}
    client.create_run("order", inputs, "chain", id=run_id, project_name=project)
    client.flush()
    read = client.read_run(run_id)
    assert read.inputs == inputs
    observed = list(read.inputs)
    record_property("observed_key_order", observed)
    assert sorted(observed) == ["a", "b", "c"]
