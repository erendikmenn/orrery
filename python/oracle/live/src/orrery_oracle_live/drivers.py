"""Contract-built HTTP producers and read clients; every exchange is ledgered.

Spec: langsmith-compat 4.2, 4.4-4.6; data-model 3.3, 4.1, 8.4.
"""

import base64
import gzip
import json
import time
from dataclasses import dataclass
from decimal import Decimal
from email import policy
from email.parser import BytesParser
from pathlib import Path
from typing import Literal
from uuid import uuid4

import httpx
import zstandard
from google.protobuf.json_format import MessageToDict, ParseDict
from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import ExportTraceServiceRequest

from orrery_oracle.ledger import answer_record, encode, operation_record, request_record
from orrery_oracle.model.canonical import Json, loads

Transport = Literal["single", "batch", "multipart", "gzip", "zstd", "otlp-json", "otlp-protobuf"]


def object_json(value: Json) -> dict[str, Json]:
    if not isinstance(value, dict):
        raise ValueError("expected JSON object")
    return value


def wire_json(value: Json) -> bytes:
    # Preserve escaped lone surrogates on L0; core loads applies the contract's repair.
    if isinstance(value, Decimal):
        if not value.is_finite():
            raise ValueError("non-finite wire number")
        return str(value).encode()
    if isinstance(value, dict):
        return (
            b"{"
            + b",".join(wire_json(key) + b":" + wire_json(item) for key, item in value.items())
            + b"}"
        )
    if isinstance(value, list):
        return b"[" + b",".join(wire_json(item) for item in value) + b"]"
    return json.dumps(value, ensure_ascii=True, separators=(",", ":"), allow_nan=False).encode()


@dataclass(frozen=True)
class Operation:
    kind: Literal["post", "patch", "span"]
    fields: dict[str, Json]
    # A span's instrumentation scope name, which data-model 4.2 rule 7 reads; empty
    # when the request names none, and for LangSmith operations.
    scope: str = ""


@dataclass(frozen=True)
class Request:
    method: str
    path: str
    body: bytes
    protocol: str
    headers: dict[str, str]

    def operations(self) -> list[Operation]:
        """Decode the actual transmitted bytes, not a producer's pre-serialization object."""
        body = self.body
        encoding = self.headers.get("content-encoding")
        if encoding == "gzip":
            body = gzip.decompress(body)
        elif encoding == "zstd":
            body = zstandard.ZstdDecompressor().decompress(body)
        if self.protocol == "langsmith-multipart":
            message = BytesParser(policy=policy.default).parsebytes(
                ("Content-Type: " + self.headers["content-type"] + "\r\n\r\n").encode() + body
            )
            mains: list[Operation] = []
            latest: dict[str, dict[str, Json]] = {}
            for part in message.iter_parts():
                name = str(part.get_param("name", header="content-disposition"))
                pieces = name.split(".", 2)
                payload = part.get_payload(decode=True)
                if not isinstance(payload, bytes):
                    raise ValueError("multipart part has no bytes")
                if len(pieces) == 2 and pieces[0] in {"post", "patch"}:
                    fields = object_json(loads(payload))
                    latest[name] = fields
                    mains.append(Operation("post" if pieces[0] == "post" else "patch", fields))
                elif len(pieces) == 3:
                    main = latest.get(".".join(pieces[:2]))
                    if main is None:
                        raise ValueError("field without preceding main part")
                    main[pieces[2]] = loads(payload)
                else:
                    raise ValueError("unsupported multipart operation")
            return mains
        if self.protocol.startswith("otlp-http"):
            if self.protocol.endswith("protobuf"):
                message_pb = ExportTraceServiceRequest.FromString(body)
                # OTLP JSON uses hex IDs; protobuf JSON normally uses base64 bytes.
                value = object_json(loads(json.dumps(MessageToDict(message_pb))))
                scoped = _scoped_spans(value)
                for _, span in scoped:
                    for key in ("traceId", "spanId", "parentSpanId"):
                        if isinstance(span.get(key), str):
                            span[key] = base64.b64decode(str(span[key])).hex()
            else:
                scoped = _scoped_spans(object_json(loads(body)))
            return [Operation("span", span, scope) for scope, span in scoped]
        if self.protocol == "langsmith-batch":
            batch = object_json(loads(body))
            result: list[Operation] = []
            for kind in ("post", "patch"):
                ops = batch.get(kind, [])
                if not isinstance(ops, list):
                    raise ValueError("batch operations must be arrays")
                result.extend(Operation(kind, object_json(op)) for op in ops)
            return result
        if self.protocol in {"langsmith-run", "langsmith-patch"}:
            return [
                Operation("post" if self.method == "POST" else "patch", object_json(loads(body)))
            ]
        return []


def _spans(value: dict[str, Json]) -> list[dict[str, Json]]:
    return [span for _, span in _scoped_spans(value)]


def _scoped_spans(value: dict[str, Json]) -> list[tuple[str, dict[str, Json]]]:
    """Each span with the name of its instrumentation scope ("" when it has none)."""
    result: list[tuple[str, dict[str, Json]]] = []
    resources = value.get("resourceSpans", [])
    if not isinstance(resources, list):
        raise ValueError("resourceSpans must be an array")
    for resource in resources:
        scopes = object_json(resource).get("scopeSpans", [])
        if not isinstance(scopes, list):
            raise ValueError("scopeSpans must be an array")
        for scope in scopes:
            spans = object_json(scope).get("spans", [])
            if not isinstance(spans, list):
                raise ValueError("spans must be an array")
            named = object_json(scope).get("scope", {})
            name = object_json(named).get("name", "") if named else ""
            result.extend((str(name), object_json(span)) for span in spans)
    return result


def langsmith(ops: list[Operation], transport: Transport) -> Request:
    """Build SDK-compatible single, batch, or split-field multipart operations."""
    if not ops or any(op.kind == "span" for op in ops):
        raise ValueError("LangSmith needs post/patch operations")
    headers = {"content-type": "application/json"}
    if transport == "single":
        if len(ops) != 1:
            raise ValueError("single accepts exactly one operation")
        op = ops[0]
        create = op.kind == "post"
        return Request(
            "POST" if create else "PATCH",
            "/langsmith/runs" + ("" if create else "/" + str(op.fields["id"])),
            wire_json(op.fields),
            "langsmith-run" if create else "langsmith-patch",
            headers,
        )
    if transport == "batch":
        body = wire_json(
            {kind: [op.fields for op in ops if op.kind == kind] for kind in ("post", "patch")}
        )
        return Request("POST", "/langsmith/runs/batch", body, "langsmith-batch", headers)
    if transport not in {"multipart", "gzip", "zstd"}:
        raise ValueError("invalid LangSmith transport")
    boundary = "oracle-" + uuid4().hex
    parts: list[bytes] = []
    for op in ops:
        name = op.kind + "." + str(op.fields["id"])
        fields = dict(op.fields)
        payload_parts = [
            (name + "." + key, fields.pop(key))
            for key in ("inputs", "outputs", "extra", "error", "events", "serialized")
            if key in fields
        ]
        for part_name, value in [(name, fields), *payload_parts]:
            parts.append(
                (
                    f'--{boundary}\r\nContent-Disposition: form-data; name="{part_name}"'
                    "\r\nContent-Type: application/json\r\n\r\n"
                ).encode()
                + wire_json(value)
                + b"\r\n"
            )
    body = b"".join(parts) + f"--{boundary}--\r\n".encode()
    headers["content-type"] = "multipart/form-data; boundary=" + boundary
    if transport == "gzip":
        body = gzip.compress(body, mtime=0)
        headers["content-encoding"] = "gzip"
    elif transport == "zstd":
        body = zstandard.ZstdCompressor(write_checksum=True).compress(body)
        headers["content-encoding"] = "zstd"
    return Request("POST", "/langsmith/runs/multipart", body, "langsmith-multipart", headers)


def otlp(spans: list[dict[str, Json]], *, protobuf: bool) -> Request:
    value: dict[str, Json] = {
        "resourceSpans": [{"scopeSpans": [{"spans": [span for span in spans]}]}]
    }
    if protobuf:
        # Convert only ID bytes to protobuf JSON's representation before ParseDict.
        converted = object_json(loads(wire_json(value)))
        for span in _spans(converted):
            for key in ("traceId", "spanId", "parentSpanId"):
                if key in span:
                    span[key] = base64.b64encode(bytes.fromhex(str(span[key]))).decode()
        message = ParseDict(converted, ExportTraceServiceRequest())
        body = message.SerializeToString(deterministic=True)
    else:
        body = wire_json(value)
    return Request(
        "POST",
        "/v1/traces",
        body,
        "otlp-http-protobuf" if protobuf else "otlp-http-json",
        {"content-type": "application/x-protobuf" if protobuf else "application/json"},
    )


def retry_after(headers: dict[str, str]) -> float | None:
    """A `Retry-After` of whole seconds, at most 5, else none."""
    value = {key.lower(): item for key, item in headers.items()}.get("retry-after", "")
    return min(float(value), 5.0) if value.isdigit() else None


@dataclass(frozen=True)
class Answer:
    req: str
    status: int
    body: Json
    headers: dict[str, str]
    sent_us: int
    acked_us: int


class Driver:
    """Synchronous serial lane, with no inherited proxies or authentication headers."""

    def __init__(self, endpoint: str, ledger: Path, scenario: str) -> None:
        self.client = httpx.Client(base_url=endpoint, timeout=30, trust_env=False)
        self.ledger = ledger
        self.scenario = scenario
        # Reads answered 503 with `Retry-After` and sent again (the read deadline of a
        # loaded trace store, architecture 5.1): an availability count, not a result.
        self.unavailable = 0
        ledger.parent.mkdir(parents=True, exist_ok=True)

    def close(self) -> None:
        self.client.close()

    def send(
        self, request: Request, workspace: str = "", *, req: str | None = None, attempt: int = 1
    ) -> Answer:
        req = req or str(uuid4())
        headers = dict(request.headers)
        if workspace:
            headers[
                "x-tenant-id" if request.path.startswith("/langsmith/") else "x-workspace-id"
            ] = workspace
        sent = time.time_ns() // 1000
        records = [
            request_record(
                req,
                attempt,
                method=request.method,
                path=request.path,
                body=request.body,
                sent_at_us=sent,
                protocol=request.protocol,
                workspace=workspace,
                scenario=self.scenario,
                headers=headers,
            )
        ]
        records.extend(
            operation_record(req, attempt, index, kind=op.kind, fields=op.fields)
            for index, op in enumerate(request.operations())
        )
        with self.ledger.open("a") as ledger:
            ledger.write(encode(records))
        try:
            response = self.client.request(
                request.method, request.path, content=request.body, headers=headers
            )
        except httpx.HTTPError as error:
            with self.ledger.open("a") as ledger:
                ledger.write(
                    encode(
                        [
                            answer_record(
                                req,
                                attempt,
                                status=None,
                                acked_at_us=time.time_ns() // 1000,
                                body=type(error).__name__,
                            )
                        ]
                    )
                )
            raise
        acked = time.time_ns() // 1000
        try:
            body = loads(response.content) if response.content else None
        except ValueError:
            body = {"raw_b64": base64.b64encode(response.content).decode()}
        answer = Answer(req, response.status_code, body, dict(response.headers), sent, acked)
        with self.ledger.open("a") as ledger:
            ledger.write(
                encode(
                    [
                        answer_record(
                            req,
                            attempt,
                            status=answer.status,
                            acked_at_us=acked,
                            body=body,
                            headers=answer.headers,
                        )
                    ]
                )
            )
        return answer

    def api(self, method: str, path: str, workspace: str = "", body: Json = None) -> Answer:
        request = Request(
            method,
            path,
            wire_json(body) if body is not None else b"",
            "read" if method == "GET" else "metadata",
            {"content-type": "application/json"},
        )
        answer = self.send(request, workspace)
        # A read the trace store could not answer in time is a 503 with `Retry-After`,
        # which a client sends again after that wait (a run query is a read too). The
        # same bytes go again as the next attempt of the same send; only reads are
        # resent, and only three times.
        read = method == "GET" or path.split("?")[0].endswith("/runs/query")
        attempt = 1
        while read and answer.status == 503 and attempt < 4:
            wait = retry_after(answer.headers)
            if wait is None:
                break
            self.unavailable += 1
            time.sleep(wait)
            attempt += 1
            answer = self.send(request, workspace, req=answer.req, attempt=attempt)
        return answer

    def detail(self, workspace: str, run_id: str, *, native: bool) -> Answer:
        return self.api(
            "GET", ("/api/v1" if native else "/langsmith") + "/runs/" + run_id, workspace
        )

    def tree(self, workspace: str, trace_id: str) -> Answer:
        return self.api("GET", "/api/v1/traces/" + trace_id, workspace)

    def query(self, workspace: str, body: dict[str, Json], *, native: bool) -> Answer:
        return self.api(
            "POST", ("/api/v1" if native else "/langsmith") + "/runs/query", workspace, body
        )
