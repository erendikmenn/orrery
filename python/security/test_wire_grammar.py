"""ING-058 and OTLP-049: raw request grammar on the ingest routes.

Requests go through the real listener byte by byte. The oracle has three parts:
only documented statuses, never a 5xx; an archive record exactly when the
request was accepted; the server still answers ``GET /langsmith/info`` after it.
"""

from __future__ import annotations

import gzip
import json
import random
import struct
import time
from collections.abc import Callable
from dataclasses import dataclass
from typing import Any

import pytest
import zstandard
from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import ExportTraceServiceRequest
from opentelemetry.proto.trace.v1.trace_pb2 import Span

from security.stack import Stack, uid
from security.test_limit_payloads import otlp
from security.test_limits import run_body
from security.wire import chunked, http1, http2, request_head

BOUNDARY = "grammar"
INGEST_STATUSES = {202, 400, 401, 409, 413, 415, 422}
OTLP_STATUSES = {200, 400, 401, 413, 415}
GRPC_PATH = "/opentelemetry.proto.collector.trace.v1.TraceService/Export"
GRPC_ACCEPTED = "0"
# google.rpc codes the contract documents; never 2 (UNKNOWN) or 13 (INTERNAL).
GRPC_DOCUMENTED = {GRPC_ACCEPTED, "3", "8", "12", "16"}


def archive_segments(stack: Stack) -> set[str]:
    return {str(path) for path in stack.blobs.glob("archive/**/*.zst")}


def assert_archive(stack: Stack, before: set[str], accepted: bool, label: str) -> None:
    """A group commits within 250 ms: wait for one when accepted, past one otherwise."""
    deadline = time.monotonic() + (3 if accepted else 0.4)
    while time.monotonic() < deadline:
        if archive_segments(stack) - before:
            break
        time.sleep(0.02)
    grew = bool(archive_segments(stack) - before)
    assert grew is accepted, (label, "archived" if grew else "not archived")


def still_serving(stack: Stack, label: str) -> None:
    assert stack.http.get(stack.endpoint + "/langsmith/info").status_code == 200, label


def multipart(run: dict[str, Any]) -> bytes:
    return (
        f'--{BOUNDARY}\r\nContent-Disposition: form-data; name="post.{run["id"]}"\r\n'
        "Content-Type: application/json\r\n\r\n" + json.dumps(run) + f"\r\n--{BOUNDARY}--\r\n"
    ).encode()


@dataclass(frozen=True)
class Route:
    name: str
    method: str
    path: str
    media: str
    body: Callable[[dict[str, Any]], bytes]


ROUTES = [
    Route(
        "multipart",
        "POST",
        "/langsmith/runs/multipart",
        f"multipart/form-data; boundary={BOUNDARY}",
        multipart,
    ),
    Route(
        "batch",
        "POST",
        "/langsmith/runs/batch",
        "application/json",
        lambda run: json.dumps({"post": [run]}).encode(),
    ),
    Route(
        "single", "POST", "/langsmith/runs", "application/json", lambda r: json.dumps(r).encode()
    ),
    Route(
        "patch",
        "PATCH",
        "/langsmith/runs/{id}",
        "application/json",
        lambda run: json.dumps({"outputs": {"patched": run["id"]}}).encode(),
    ),
]


@dataclass(frozen=True)
class Exchange:
    """What a case sends, once the route and body are known."""

    chunks: list[bytes]
    half_close: bool = False


def plain(head: Callable[..., bytes], body: bytes, media: str) -> Exchange:
    return Exchange([head(("Content-Type", media), ("Content-Length", str(len(body)))) + body])


def encoded(encoding: str, packer: Callable[[bytes], bytes]) -> Callable[..., Exchange]:
    def build(head: Callable[..., bytes], body: bytes, media: str) -> Exchange:
        wire = packer(body)
        return Exchange(
            [
                head(
                    ("Content-Type", media),
                    ("Content-Encoding", encoding),
                    ("Content-Length", str(len(wire))),
                )
                + wire
            ]
        )

    return build


def zstd(body: bytes) -> bytes:
    return zstandard.ZstdCompressor().compress(body)


def split_lengths(first: str, second: str) -> Callable[..., Exchange]:
    def build(head: Callable[..., bytes], body: bytes, media: str) -> Exchange:
        return Exchange(
            [
                head(("Content-Type", media), ("Content-Length", first), ("Content-Length", second))
                + body
            ]
        )

    return build


def two_encodings(head: Callable[..., bytes], body: bytes, media: str) -> Exchange:
    wire = zstd(gzip.compress(body))
    return Exchange(
        [
            head(
                ("Content-Type", media),
                ("Content-Encoding", "gzip"),
                ("Content-Encoding", "zstd"),
                ("Content-Length", str(len(wire))),
            )
            + wire
        ]
    )


def two_types(head: Callable[..., bytes], body: bytes, media: str) -> Exchange:
    return Exchange(
        [
            head(
                ("Content-Type", media),
                ("Content-Type", "text/plain"),
                ("Content-Length", str(len(body))),
            )
            + body
        ]
    )


def short_length(head: Callable[..., bytes], body: bytes, media: str) -> Exchange:
    return Exchange([head(("Content-Type", media), ("Content-Length", str(len(body) - 5))) + body])


def long_length(head: Callable[..., bytes], body: bytes, media: str) -> Exchange:
    return Exchange(
        [head(("Content-Type", media), ("Content-Length", str(len(body) + 5))) + body],
        half_close=True,
    )


def length_and_chunked(head: Callable[..., bytes], body: bytes, media: str) -> Exchange:
    return Exchange(
        [
            head(
                ("Content-Type", media),
                ("Content-Length", str(len(body))),
                ("Transfer-Encoding", "chunked"),
            )
            + chunked([body])
        ]
    )


def expect_continue(head: Callable[..., bytes], body: bytes, media: str) -> Exchange:
    return Exchange(
        [
            head(
                ("Content-Type", media),
                ("Expect", "100-continue"),
                ("Content-Length", str(len(body))),
            ),
            body,
        ]
    )


def whole_chunked(head: Callable[..., bytes], body: bytes, media: str) -> Exchange:
    return Exchange(
        [head(("Content-Type", media), ("Transfer-Encoding", "chunked")), chunked([body])]
    )


def split_inside_delimiters(head: Callable[..., bytes], body: bytes, media: str) -> Exchange:
    """Chunk edges in the middle of every delimiter and header of the body."""
    cuts = sorted({index + 3 for index in range(len(body)) if body.startswith(b"--", index)})
    pieces = [body[a:b] for a, b in zip([0, *cuts], [*cuts, len(body)], strict=True)]
    return Exchange(
        [head(("Content-Type", media), ("Transfer-Encoding", "chunked")), chunked(pieces)]
    )


def bad_chunk_size(head: Callable[..., bytes], body: bytes, media: str) -> Exchange:
    return Exchange(
        [head(("Content-Type", media), ("Transfer-Encoding", "chunked")) + b"zz\r\n" + body]
    )


def no_type(head: Callable[..., bytes], body: bytes, _: str) -> Exchange:
    return Exchange([head(("Content-Length", str(len(body)))) + body])


def empty_body(head: Callable[..., bytes], _: bytes, media: str) -> Exchange:
    return Exchange([head(("Content-Type", media), ("Content-Length", "0"))])


GRAMMAR: dict[str, tuple[Callable[..., Exchange], set[int] | None]] = {
    # name: builder and the statuses this case may take; None is the documented set.
    "plain": (plain, {202}),
    "gzip": (encoded("gzip", gzip.compress), {202}),
    "zstd": (encoded("zstd", zstd), {202}),
    "upper_case_gzip": (encoded("GZIP", gzip.compress), {202, 422}),
    "mixed_case_zstd": (encoded("ZsTd", zstd), {202, 422}),
    "stacked_list": (encoded("gzip, zstd", lambda b: zstd(gzip.compress(b))), {422}),
    "two_encoding_headers": (two_encodings, {422}),
    "two_content_types": (two_types, None),
    "contradictory_lengths": (split_lengths("1", "2"), {400}),
    "short_length": (short_length, {400, 422}),
    "long_length": (long_length, {400, 422}),
    "length_and_chunked": (length_and_chunked, {202, 400}),
    "expect_continue": (expect_continue, {202}),
    "chunked": (whole_chunked, {202}),
    "split_delimiters": (split_inside_delimiters, {202}),
    "bad_chunk_size": (bad_chunk_size, {400}),
    "no_content_type": (no_type, None),
    "empty_body": (empty_body, {400, 422}),
}


def port_of(stack: Stack, mode: str) -> int:
    return int(stack.env["ORRERY_E2E_AUTH_PORT" if mode == "api-key" else "ORRERY_E2E_PORT"])


def credentials(stack: Stack, mode: str) -> list[tuple[str, str]]:
    return [("x-api-key", stack.tenants[0].keys["valid"])] if mode == "api-key" else []


def prepared(stack: Stack, route: Route, mode: str) -> tuple[str, bytes]:
    """The path and body of a fresh request; a patch needs a run to change."""
    run = run_body()
    path = route.path.format(id=run["id"])
    if route.name == "patch":
        created = stack.http.post(
            f"http://127.0.0.1:{port_of(stack, mode)}/langsmith/runs",
            json=run,
            headers=dict(credentials(stack, mode)),
        )
        assert created.status_code == 202
        time.sleep(0.3)  # Its own archive group must not count for the patch.
    return path, route.body(run)


@pytest.mark.parametrize("mode", ["api-key", "local"])
@pytest.mark.parametrize("route", ROUTES, ids=[route.name for route in ROUTES])
@pytest.mark.parametrize("case", list(GRAMMAR))
def test_ing058_http1_grammar_on_the_ingest_routes(
    stack: Stack, mode: str, route: Route, case: str
) -> None:
    build, allowed = GRAMMAR[case]
    path, body = prepared(stack, route, mode)

    def head(*headers: tuple[str, str]) -> bytes:
        return request_head(
            port_of(stack, mode), route.method, path, [*credentials(stack, mode), *headers]
        )

    exchange = build(head, body, route.media)
    before = archive_segments(stack)
    status = http1(port_of(stack, mode), exchange.chunks, half_close=exchange.half_close)
    label = f"{route.name}/{case}/{mode}: {status}"
    assert status in (allowed if allowed is not None else INGEST_STATUSES), label
    assert_archive(stack, before, status == 202, label)
    still_serving(stack, label)


@pytest.mark.parametrize("route", ROUTES, ids=[route.name for route in ROUTES])
def test_ing058_a_request_without_a_key_is_401_and_archives_nothing(
    stack: Stack, route: Route
) -> None:
    path, body = prepared(stack, route, "local")
    before = archive_segments(stack)
    wire = request_head(
        port_of(stack, "api-key"),
        route.method,
        path,
        [("Content-Type", route.media), ("Content-Length", str(len(body)))],
    )
    status = http1(port_of(stack, "api-key"), [wire + body])
    assert status == 401
    assert_archive(stack, before, False, route.name)


@pytest.mark.parametrize("mode", ["api-key", "local"])
@pytest.mark.parametrize("route", ROUTES, ids=[route.name for route in ROUTES])
@pytest.mark.parametrize(
    ("encoding", "expected"), [("identity", 202), ("gzip", 202), ("gzip, zstd", 422)]
)
def test_ing058_http2_requests_answer_like_http1(
    stack: Stack, mode: str, route: Route, encoding: str, expected: int
) -> None:
    path, body = prepared(stack, route, mode)
    wire = gzip.compress(body) if encoding == "gzip" else body
    headers = [
        *credentials(stack, mode),
        ("content-type", route.media),
        ("content-encoding", encoding),
    ]
    before = archive_segments(stack)
    answer = http2(port_of(stack, mode), route.method, path, headers, [wire])
    label = f"{route.name}/{encoding}/{mode}: {answer.status}"
    assert answer.status == expected, label
    assert_archive(stack, before, expected == 202, label)
    still_serving(stack, label)


@pytest.mark.parametrize("seed", range(12))
def test_ing058_random_chunk_edges_keep_the_request_and_byte_flips_stay_documented(
    stack: Stack, seed: int
) -> None:
    rng = random.Random(seed)
    run = run_body()
    run["inputs"] = {"seed": seed, "text": "é" * rng.randint(0, 200)}
    body = multipart(run)
    route = ROUTES[0]
    edges = sorted(rng.sample(range(1, len(body)), rng.randint(1, 12)))
    pieces = [body[a:b] for a, b in zip([0, *edges], [*edges, len(body)], strict=True)]
    head = request_head(
        port_of(stack, "api-key"),
        route.method,
        route.path,
        [
            *credentials(stack, "api-key"),
            ("Content-Type", route.media),
            ("Transfer-Encoding", "chunked"),
        ],
    )
    assert http1(port_of(stack, "api-key"), [head, chunked(pieces)]) == 202
    read = stack.request(stack.tenants[0], "GET", f"/langsmith/runs/{run['id']}")
    assert read.status_code == 200
    assert read.json()["inputs"] == run["inputs"]
    flipped = bytearray(body)
    for _ in range(rng.randint(1, 8)):
        flipped[rng.randrange(len(flipped))] ^= 1 << rng.randrange(8)
    before = archive_segments(stack)
    status = http1(port_of(stack, "api-key"), [head, chunked([bytes(flipped)])])
    assert status in INGEST_STATUSES, status
    assert_archive(stack, before, status == 202, f"seed {seed}: {status}")
    still_serving(stack, f"seed {seed}")


def otlp_json() -> bytes:
    return json.dumps(otlp({})).encode()


def otlp_protobuf() -> bytes:
    request = ExportTraceServiceRequest()
    span = request.resource_spans.add().scope_spans.add().spans.add()
    now = time.time_ns() - 1_000_000_000
    span.trace_id = bytes.fromhex(uid().replace("-", ""))
    span.span_id = bytes.fromhex(uid().replace("-", "")[:16])
    span.name = "grammar"
    span.kind = Span.SPAN_KIND_INTERNAL
    span.start_time_unix_nano = now
    span.end_time_unix_nano = now + 1000
    return bytes(request.SerializeToString())


PROTOBUF = "application/x-protobuf"
OTLP_CASES: dict[str, tuple[Callable[[], bytes], list[tuple[str, str]], set[int] | None]] = {
    "json": (otlp_json, [("Content-Type", "application/json")], {200}),
    "protobuf": (otlp_protobuf, [("Content-Type", PROTOBUF)], {200}),
    "upper_case_type": (otlp_json, [("Content-Type", "APPLICATION/JSON")], {200, 415}),
    "type_with_charset": (otlp_json, [("Content-Type", "application/json; charset=utf-8")], {200}),
    "unknown_type": (otlp_json, [("Content-Type", "text/plain")], {415}),
    "no_type": (otlp_protobuf, [], {200, 415}),
    "json_as_protobuf": (otlp_json, [("Content-Type", PROTOBUF)], {400}),
    "protobuf_as_json": (otlp_protobuf, [("Content-Type", "application/json")], {400}),
    "two_types": (
        otlp_json,
        [("Content-Type", "application/json"), ("Content-Type", PROTOBUF)],
        None,
    ),
}
OTLP_ENCODINGS: dict[str, tuple[str | None, Callable[[bytes], bytes], set[int] | None]] = {
    "identity": (None, lambda body: body, None),
    "gzip": ("gzip", gzip.compress, None),
    "zstd": ("zstd", zstd, None),
    "upper_case": ("GZIP", gzip.compress, None),
    "stacked": ("gzip, zstd", lambda body: zstd(gzip.compress(body)), {400, 415}),
    "unknown": ("br", lambda body: body, {400, 415}),
    "not_compressed": ("gzip", lambda body: body, {400, 415}),
}


@pytest.mark.parametrize("mode", ["api-key", "local"])
@pytest.mark.parametrize("path", ["/v1/traces", "/langsmith/otel/v1/traces"])
@pytest.mark.parametrize("encoding", list(OTLP_ENCODINGS))
@pytest.mark.parametrize("case", list(OTLP_CASES))
def test_otlp049_http_grammar(stack: Stack, mode: str, path: str, encoding: str, case: str) -> None:
    make, headers, allowed = OTLP_CASES[case]
    name, pack, refused = OTLP_ENCODINGS[encoding]
    body = pack(make())
    sent = [*credentials(stack, mode), *headers, ("Content-Length", str(len(body)))]
    if name:
        sent.append(("Content-Encoding", name))
    before = archive_segments(stack)
    status = http1(
        port_of(stack, mode), [request_head(port_of(stack, mode), "POST", path, sent) + body]
    )
    label = f"{path}/{case}/{encoding}/{mode}: {status}"
    assert status in (refused or allowed or OTLP_STATUSES), label
    assert_archive(stack, before, status == 200, label)
    still_serving(stack, label)


def frame(message: bytes, compressed: int = 0) -> bytes:
    return struct.pack(">BI", compressed, len(message)) + message


GRPC_CASES: dict[str, tuple[list[tuple[str, str]], Callable[[bytes], list[bytes]], set[str]]] = {
    "plain": ([], lambda m: [frame(m)], {GRPC_ACCEPTED}),
    "gzip": ([("grpc-encoding", "gzip")], lambda m: [frame(gzip.compress(m), 1)], {GRPC_ACCEPTED}),
    "zstd": ([("grpc-encoding", "zstd")], lambda m: [frame(zstd(m), 1)], {GRPC_ACCEPTED}),
    "encoding_but_flag_clear": ([("grpc-encoding", "gzip")], lambda m: [frame(m)], {GRPC_ACCEPTED}),
    "flag_without_encoding": ([], lambda m: [frame(gzip.compress(m), 1)], {"3", "12"}),
    "unknown_encoding": ([("grpc-encoding", "br")], lambda m: [frame(m, 1)], {"12"}),
    "upper_case_encoding": (
        [("grpc-encoding", "GZIP")],
        lambda m: [frame(gzip.compress(m), 1)],
        {GRPC_ACCEPTED, "3", "12"},
    ),
    "not_compressed_data": ([("grpc-encoding", "gzip")], lambda m: [frame(m, 1)], {"3"}),
    "truncated_frame": ([], lambda m: [frame(m)[:-3]], {"3", "12"}),
    "short_prefix": ([], lambda m: [b"\x00\x00"], {"3", "12"}),
    "declared_too_big": ([], lambda m: [struct.pack(">BI", 0, 1 << 30) + m], {"3", "8"}),
    "two_messages": ([], lambda m: [frame(m) + frame(m)], {"3", "12"}),
    "split_frames": ([], lambda m: [frame(m)[:3], frame(m)[3:]], {GRPC_ACCEPTED}),
    "garbage": ([], lambda m: [frame(b"\xff\xff\xff\xff")], {"3"}),
    "no_message": ([], lambda m: [], {"3", "12"}),
}


@pytest.mark.parametrize("mode", ["api-key", "local"])
@pytest.mark.parametrize("case", list(GRPC_CASES))
def test_otlp049_grpc_grammar(stack: Stack, mode: str, case: str) -> None:
    extra, frames, allowed = GRPC_CASES[case]
    port = int(
        stack.env["ORRERY_E2E_AUTH_GRPC_PORT" if mode == "api-key" else "ORRERY_E2E_GRPC_PORT"]
    )
    before = archive_segments(stack)
    answer = http2(
        port,
        "POST",
        GRPC_PATH,
        [
            *credentials(stack, mode),
            ("content-type", "application/grpc"),
            ("te", "trailers"),
            *extra,
        ],
        frames(otlp_protobuf()),
    )
    label = f"{case}/{mode}: grpc-status {answer.grpc_status}"
    assert answer.grpc_status in allowed, label
    assert answer.grpc_status in GRPC_DOCUMENTED, label
    assert_archive(stack, before, answer.grpc_status == GRPC_ACCEPTED, label)
    still_serving(stack, label)
