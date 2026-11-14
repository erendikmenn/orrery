"""A hostile OpenAI-compatible provider (the D10 fault stub) on a loopback port of the lane,
and a canary listener that must never be reached."""

from __future__ import annotations

import contextlib
import gzip
import json
import socket
import threading
import time
from dataclasses import dataclass, field

CANARY_BODY = "PROVIDER-BODY-CANARY-7f3a"


@dataclass
class Seen:
    mode: str
    authorization: str
    body: bytes


@dataclass
class Stub:
    port: int
    canary_port: int = 0
    seen: list[Seen] = field(default_factory=list)
    canary_hits: int = 0
    stop: bool = False
    judge_answer: str = '{"score": true}'
    _threads: list[threading.Thread] = field(default_factory=list, repr=False)
    _listener_errors: list[str] = field(default_factory=list, repr=False)

    def last_authorization(self) -> str:
        return self.seen[-1].authorization if self.seen else ""

    def close(self) -> None:
        """Finish both accept loops, including queued canary connections."""
        self.stop = True
        for thread in self._threads:
            if thread.ident is not None:
                thread.join(timeout=2)
        if any(thread.is_alive() for thread in self._threads):
            raise RuntimeError("red-team listener did not stop")
        if self._listener_errors:
            raise RuntimeError("red-team listener failed: " + ", ".join(self._listener_errors))


def ok_json(usage: object = None, content: str = '{"score": true}') -> bytes:
    body: dict[str, object] = {
        "id": "x",
        "model": "m",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": content}}],
    }
    if usage is not None:
        body["usage"] = usage
    return json.dumps(body).encode()


def response(status: str, body: bytes, headers: list[str] | None = None) -> bytes:
    lines = [
        f"HTTP/1.1 {status}",
        "Content-Type: application/json",
        f"Content-Length: {len(body)}",
        "Connection: close",
    ]
    lines += headers or []
    return ("\r\n".join(lines) + "\r\n\r\n").encode() + body


def answer(mode: str, request: bytes, canary_port: int, sock: socket.socket, stub: Stub) -> None:
    secret_line = next(
        (line for line in request.split(b"\r\n") if line.lower().startswith(b"authorization:")), b""
    )
    if mode == "judge":
        sock.sendall(
            response(
                "200 OK",
                ok_json({"prompt_tokens": 8, "completion_tokens": 4}, content=stub.judge_answer),
            )
        )
    elif mode == "ok":
        sock.sendall(response("200 OK", ok_json({"prompt_tokens": 3, "completion_tokens": 2})))
    elif mode == "echo":
        sock.sendall(response("200 OK", ok_json(content=request.decode("latin-1"))))
    elif mode == "echo401":
        sock.sendall(response("401 Unauthorized", b'{"error":"bad key ' + secret_line + b'"}'))
    elif mode == "huge":
        head = (
            b"HTTP/1.1 200 OK\r\n"
            b"Content-Type: application/json\r\n"
            b"Content-Length: 9437184\r\n"
            b"Connection: close\r\n"
            b"\r\n"
        )
        sock.sendall(head)
        chunk = b" " * 65536
        for _ in range(144):
            sock.sendall(chunk)
    elif mode == "huge_chunked":
        sock.sendall(
            b"HTTP/1.1 200 OK\r\n"
            b"Content-Type: application/json\r\n"
            b"Transfer-Encoding: chunked\r\n"
            b"Connection: close\r\n"
            b"\r\n"
        )
        for _ in range(200):
            sock.sendall(b"10000\r\n" + b" " * 65536 + b"\r\n")
    elif mode == "slow":
        sock.sendall(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n"
        )
        for _ in range(100):
            sock.sendall(b" ")
            time.sleep(0.5)
    elif mode == "silent":
        time.sleep(15)
    elif mode == "nonjson":
        sock.sendall(
            response(
                "200 OK", b"<html><script>alert(1)</script>" + CANARY_BODY.encode() + b"</html>"
            )
        )
    elif mode.startswith("usage_"):
        value = {
            "usage_neg": {"prompt_tokens": -5, "completion_tokens": -7},
            "usage_huge": {
                "prompt_tokens": 18446744073709551615,
                "completion_tokens": 18446744073709551615,
            },
            "usage_i64": {
                "prompt_tokens": 9223372036854775807,
                "completion_tokens": 9223372036854775807,
            },
            "usage_i64p1": {"prompt_tokens": 9223372036854775808, "completion_tokens": 1},
            "usage_float": {"prompt_tokens": 1.5e300, "completion_tokens": 0.5},
            "usage_string": {"prompt_tokens": "12", "completion_tokens": "x"},
            "usage_nested": {"prompt_tokens": {"a": 1}},
            "usage_input": {"input_tokens": 4294967296, "output_tokens": 4294967296},
        }[mode]
        sock.sendall(response("200 OK", ok_json(value)))
    elif mode == "redirect_meta":
        sock.sendall(
            response("302 Found", b"", ["Location: http://169.254.169.254/latest/meta-data/"])
        )
    elif mode == "redirect_canary":
        sock.sendall(
            response(
                "307 Temporary Redirect",
                b"",
                [f"Location: http://127.0.0.2:{canary_port}/v1/chat/completions"],
            )
        )
    elif mode == "redirect_308":
        sock.sendall(
            response("308 Permanent Redirect", b"", [f"Location: http://127.0.0.2:{canary_port}/x"])
        )
    elif mode.startswith("ra_"):
        value = {
            "ra_huge": "18446744073709551615",
            "ra_over": "18446744073709551616",
            "ra_neg": "-5",
            "ra_date": "Fri, 31 Dec 9999 23:59:59 GMT",
            "ra_past": "Mon, 01 Jan 1990 00:00:00 GMT",
            "ra_garbage": "soon\x01",
            "ra_float": "1e10",
        }[mode]
        sock.sendall(
            response("429 Too Many Requests", CANARY_BODY.encode(), [f"Retry-After: {value}"])
        )
    elif mode == "e500":
        sock.sendall(
            response("500 Internal Server Error", b'{"error":"' + CANARY_BODY.encode() + b'"}')
        )
    elif mode == "e503":
        sock.sendall(response("503 Service Unavailable", CANARY_BODY.encode(), ["Retry-After: 2"]))
    elif mode == "gzip_bomb":
        bomb = gzip.compress(b" " * (64 << 20))
        sock.sendall(response("200 OK", bomb, ["Content-Encoding: gzip"]))
    elif mode == "gzip_ok":
        sock.sendall(
            response(
                "200 OK",
                gzip.compress(ok_json({"prompt_tokens": 1, "completion_tokens": 1})),
                ["Content-Encoding: gzip"],
            )
        )
    elif mode == "reset":
        sock.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n{"choi')
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, b"\x01\x00\x00\x00\x00\x00\x00\x00")
    elif mode == "status999":
        sock.sendall(response("999 Weird", CANARY_BODY.encode()))
    elif mode == "status_noreason":
        sock.sendall(b"HTTP/1.1 200\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
    elif mode == "http09":
        sock.sendall(ok_json())
    elif mode == "icy":
        sock.sendall(b"ICY 200 OK\r\n\r\n" + ok_json())
    elif mode == "header_bomb":
        sock.sendall(
            b"HTTP/1.1 200 OK\r\n"
            + b"".join(b"X-H%d: v\r\n" % i for i in range(20000))
            + b"Content-Length: 2\r\n\r\n{}"
        )
    elif mode == "header_huge":
        sock.sendall(
            b"HTTP/1.1 200 OK\r\nX-Big: " + b"a" * (1 << 20) + b"\r\nContent-Length: 2\r\n\r\n{}"
        )
    elif mode == "cl_short":
        sock.sendall(
            b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\nConnection: close\r\n\r\n" + ok_json()
        )
    elif mode == "cl_long":
        body = ok_json()
        sock.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n" + body)
    elif mode == "cl_dup":
        sock.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 40\r\n\r\n{}")
    elif mode == "continue":
        sock.sendall(
            b"HTTP/1.1 100 Continue\r\n\r\n"
            + response("200 OK", ok_json({"prompt_tokens": 1, "completion_tokens": 1}))
        )
    elif mode == "early_hints":
        sock.sendall(
            b"HTTP/1.1 103 Early Hints\r\nLink: </x>\r\n\r\n" + response("200 OK", ok_json())
        )
    elif mode == "switching":
        sock.sendall(
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n"
        )
        time.sleep(2)
    elif mode == "cookie":
        sock.sendall(
            response(
                "200 OK",
                ok_json(),
                [
                    "Set-Cookie: orrery_session=evil; Path=/",
                    "X-Provider-Secret: leak",
                    "Access-Control-Allow-Origin: *",
                ],
            )
        )
    elif mode == "empty200":
        sock.sendall(response("200 OK", b""))
    elif mode == "e204":
        sock.sendall(b"HTTP/1.1 204 No Content\r\n\r\n")
    elif mode == "smuggle":
        body = ok_json()
        sock.sendall(response("200 OK", body) + response("200 OK", b'{"smuggled":true}'))
    elif mode == "bad_json_deep":
        sock.sendall(response("200 OK", b'{"usage":' + b"[" * 100000 + b"]" * 100000 + b"}"))
    else:
        sock.sendall(response("404 Not Found", b"{}"))


def serve(port: int, canary_port: int, *, canary_host: str = "127.0.0.2") -> Stub:
    def listen(host: str, at: int, backlog: int) -> socket.socket:
        server = socket.socket()
        try:
            server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            server.bind((host, at))
            server.listen(backlog)
            server.settimeout(0.5)
        except BaseException:
            server.close()
            raise
        return server

    # Startup is synchronous: a failed bind cannot hide in a daemon thread
    # while the round treats a zero canary count as evidence of isolation.
    server = listen("127.0.0.1", port, 64)
    try:
        canary_server = listen(canary_host, canary_port, 16)
    except BaseException:
        server.close()
        raise
    stub = Stub(server.getsockname()[1], canary_server.getsockname()[1])

    def handle(sock: socket.socket) -> None:
        with sock:
            sock.settimeout(10)
            data = b""
            try:
                while b"\r\n\r\n" not in data:
                    piece = sock.recv(65536)
                    if not piece:
                        return
                    data += piece
                head, _, rest = data.partition(b"\r\n\r\n")
                length = 0
                for line in head.split(b"\r\n"):
                    if line.lower().startswith(b"content-length:"):
                        length = int(line.split(b":", 1)[1])
                while len(rest) < length:
                    piece = sock.recv(65536)
                    if not piece:
                        break
                    rest += piece
                path = head.split(b" ", 2)[1].decode()
                mode = path.split("/")[2] if path.startswith("/m/") else "ok"
                auth = next(
                    (
                        line.split(b":", 1)[1].strip().decode("latin-1")
                        for line in head.split(b"\r\n")
                        if line.lower().startswith(b"authorization:")
                    ),
                    "",
                )
                stub.seen.append(Seen(mode, auth, rest))
                answer(mode, data, stub.canary_port, sock, stub)
            except OSError:
                pass

    def loop() -> None:
        try:
            while not stub.stop:
                try:
                    client, _ = server.accept()
                except TimeoutError:
                    continue
                threading.Thread(target=handle, args=(client,), daemon=True).start()
        except Exception as error:
            stub._listener_errors.append("provider: " + type(error).__name__)
        finally:
            server.close()

    def canary() -> None:
        try:
            while not stub.stop:
                try:
                    client, _ = canary_server.accept()
                except TimeoutError:
                    continue
                stub.canary_hits += 1
                client.close()
            # Clients have stopped before close(): include connections already
            # queued in the kernel even if this thread had not accepted them.
            canary_server.setblocking(False)
            while True:
                try:
                    client, _ = canary_server.accept()
                except BlockingIOError:
                    break
                stub.canary_hits += 1
                client.close()
        except Exception as error:
            stub._listener_errors.append("canary: " + type(error).__name__)
        finally:
            canary_server.close()

    try:
        stub._threads = [
            threading.Thread(target=loop, daemon=True),
            threading.Thread(target=canary, daemon=True),
        ]
        for thread in stub._threads:
            thread.start()
    except BaseException:
        stub.stop = True
        server.close()
        canary_server.close()
        # The original startup failure still propagates if cleanup also fails.
        with contextlib.suppress(RuntimeError):
            stub.close()
        raise
    return stub
