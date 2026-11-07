"""Raw HTTP/1.1 and HTTP/2 clients, for requests a well-behaved client never sends."""

from __future__ import annotations

import re
import socket
import time
from collections.abc import Iterable
from dataclasses import dataclass, field

import h2.config
import h2.connection
import h2.events


def http1(
    port: int, chunks: Iterable[bytes], *, half_close: bool = False, timeout: float = 5
) -> int:
    """Send the bytes as given and return the final status (0: closed without an answer)."""
    with socket.create_connection(("127.0.0.1", port), timeout=timeout) as connection:
        try:
            for chunk in chunks:
                connection.sendall(chunk)
            if half_close:
                connection.shutdown(socket.SHUT_WR)
        except OSError:
            pass
        answer = b""
        try:
            while not _complete(answer):
                data = connection.recv(65536)
                if not data:
                    break
                answer += data
        except TimeoutError:
            pass
        except OSError:
            pass
    return _status(answer)


def _heads(answer: bytes) -> list[bytes]:
    return [part for part in answer.split(b"\r\n\r\n") if part.startswith(b"HTTP/1.1 ")]


def _complete(answer: bytes) -> bool:
    heads = _heads(answer)
    return bool(heads) and not heads[-1].startswith(b"HTTP/1.1 100") and b"\r\n\r\n" in answer


def _status(answer: bytes) -> int:
    heads = _heads(answer)
    return int(heads[-1].split(b" ", 2)[1]) if heads else 0


def request_head(
    port: int, method: str, path: str, headers: Iterable[tuple[str, str]], *, close: bool = True
) -> bytes:
    lines = [f"{method} {path} HTTP/1.1", f"Host: 127.0.0.1:{port}"]
    lines += [f"{name}: {value}" for name, value in headers]
    if close:
        lines.append("Connection: close")
    return ("\r\n".join(lines) + "\r\n\r\n").encode()


def chunked(pieces: Iterable[bytes]) -> bytes:
    framed = b"".join(b"%x\r\n%s\r\n" % (len(piece), piece) for piece in pieces if piece)
    return framed + b"0\r\n\r\n"


def _answer(connection: socket.socket) -> tuple[bytes, bytes]:
    """Read one answer: its head, and whatever follows it. An empty head: closed unanswered."""
    data = b""
    while b"\r\n\r\n" not in data:
        piece = connection.recv(65536)
        if not piece:
            return b"", b""
        data += piece
    head, _, rest = data.partition(b"\r\n\r\n")
    declared = re.search(rb"(?im)^content-length:\s*(\d+)", head)
    length = int(declared[1]) if declared else 0
    while len(rest) < length:
        piece = connection.recv(65536)
        if not piece:
            return b"", b""
        rest += piece
    return head, rest[length:]


def two_writes(
    port: int, head: bytes, body: bytes, *, gap: float = 0.02, timeout: float = 5
) -> tuple[int, str]:
    """Send the head, then the body `gap` later, as httpx does; say what the connection became.

    The second value is `announced` (the answer said Connection: close, and it closed),
    `reused` (another request on it was answered), `dropped` (it closed with no such header)
    or `hung` (it said close and stayed open).
    """
    with socket.create_connection(("127.0.0.1", port), timeout=timeout) as connection:
        connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        connection.sendall(head)
        time.sleep(gap)
        connection.sendall(body)
        answer, _ = _answer(connection)
        status = int(answer.split(b" ", 2)[1]) if answer else 0
        if re.search(rb"(?im)^connection:.*\bclose\b", answer):
            try:
                return status, "hung" if connection.recv(1) else "announced"
            except TimeoutError:
                return status, "hung"
            except OSError:
                return status, "announced"
        try:
            connection.sendall(request_head(port, "GET", "/healthz", [], close=False))
            following, _ = _answer(connection)
        except OSError:
            return status, "dropped"
        return status, "reused" if following.startswith(b"HTTP/1.1 200") else "dropped"


@dataclass
class Http2Answer:
    headers: dict[str, str] = field(default_factory=dict)
    trailers: dict[str, str] = field(default_factory=dict)
    body: bytes = b""
    reset: bool = False

    @property
    def status(self) -> int:
        return int(self.headers.get(":status", "0"))

    @property
    def grpc_status(self) -> str | None:
        return self.trailers.get("grpc-status", self.headers.get("grpc-status"))


def http2(
    port: int,
    method: str,
    path: str,
    headers: Iterable[tuple[str, str]],
    frames: Iterable[bytes],
    *,
    timeout: float = 10,
) -> Http2Answer:
    """One request over cleartext HTTP/2 with prior knowledge; each frame is one DATA frame."""
    config = h2.config.H2Configuration(client_side=True, header_encoding="utf-8")
    conn = h2.connection.H2Connection(config=config)
    answer = Http2Answer()
    with socket.create_connection(("127.0.0.1", port), timeout=timeout) as sock:
        conn.initiate_connection()
        sock.sendall(conn.data_to_send())
        stream = conn.get_next_available_stream_id()
        sent = [
            (":method", method),
            (":scheme", "http"),
            (":path", path),
            (":authority", f"127.0.0.1:{port}"),
            *headers,
        ]
        conn.send_headers(stream, sent)
        pending = list(frames)
        for index, frame in enumerate(pending):
            conn.send_data(stream, frame, end_stream=index == len(pending) - 1)
        if not pending:
            conn.end_stream(stream)
        sock.sendall(conn.data_to_send())
        finished = False
        while not finished:
            try:
                data = sock.recv(65536)
            except OSError:
                break
            if not data:
                break
            for event in conn.receive_data(data):
                if isinstance(event, h2.events.ResponseReceived):
                    answer.headers = {str(k): str(v) for k, v in event.headers or []}
                elif isinstance(event, h2.events.TrailersReceived):
                    answer.trailers = {str(k): str(v) for k, v in event.headers or []}
                elif isinstance(event, h2.events.DataReceived):
                    answer.body += event.data or b""
                    conn.acknowledge_received_data(event.flow_controlled_length or 0, stream)
                elif isinstance(event, h2.events.StreamEnded):
                    finished = True
                elif isinstance(event, h2.events.StreamReset):
                    answer.reset = True
                    finished = True
                elif isinstance(event, h2.events.ConnectionTerminated):
                    finished = True
            outgoing = conn.data_to_send()
            if outgoing:
                sock.sendall(outgoing)
    return answer
