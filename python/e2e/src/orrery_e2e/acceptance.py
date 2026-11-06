"""Private processes and independent archive decoding for acceptance HTTP tests."""

from __future__ import annotations

import io
import json
import os
import struct
import subprocess
import time
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import httpx
import zstandard


def clickhouse_url() -> str:
    """The ClickHouse HTTP URL of this stack; deploy/.env.example without a deploy/.env."""
    return os.environ.get("ORRERY_CLICKHOUSE_URL", "http://127.0.0.1:18123")


def clickhouse_auth() -> tuple[str, str]:
    """The ClickHouse login of this stack, with the same fallback."""
    return (
        os.environ.get("ORRERY_CLICKHOUSE_USER", "orrery"),
        os.environ.get("ORRERY_CLICKHOUSE_PASSWORD", "orrery-dev"),
    )


@dataclass(frozen=True)
class Server:
    endpoint: str
    blobs: Path
    log: Path

    def archive(self) -> list[tuple[dict[str, Any], bytes]]:
        records = []
        for segment in sorted(self.blobs.glob("archive/**/*.zst")):
            with (
                segment.open("rb") as source,
                zstandard.ZstdDecompressor().stream_reader(source) as decoded,
            ):
                stream = io.BytesIO(decoded.read())
            while prefix := stream.read(4):
                (size,) = struct.unpack(">I", prefix)
                envelope = json.loads(stream.read(size))
                (size,) = struct.unpack(">Q", stream.read(8))
                body = stream.read(size)
                assert len(body) == size
                records.append((envelope, body))
        return records


@contextmanager
def server(
    directory: Path,
    *,
    port: int = 42104,
    log_format: str = "json",
    blob_root: Path | None = None,
    extra_args: tuple[str, ...] = (),
) -> Iterator[Server]:
    """Own and reap one real binary, using the caller's isolated store settings."""
    root = Path(__file__).resolve().parents[4]
    blobs = blob_root if blob_root is not None else directory / "blobs"
    blobs.mkdir(exist_ok=True)
    log = directory / "server.log"
    endpoint = f"http://127.0.0.1:{port}"
    with log.open("wb") as output:
        process = subprocess.Popen(
            [
                str(root / "target/debug/orrery"),
                "--role",
                "all",
                "--migrate",
                "false",
                "--listen",
                f"127.0.0.1:{port}",
                "--otlp-grpc-listen",
                f"127.0.0.1:{port + 1}",
                "--worker-command",
                "",
                "--blob-url",
                blobs.as_uri(),
                "--log-format",
                log_format,
                *extra_args,
            ],
            cwd=root,
            env=os.environ,
            stdout=output,
            stderr=subprocess.STDOUT,
        )
        try:
            with httpx.Client(base_url=endpoint, timeout=1) as http:
                for _ in range(150):
                    assert process.poll() is None, "private acceptance server exited during startup"
                    try:
                        if http.get("/healthz").text == "ok":
                            break
                    except httpx.TransportError:
                        pass
                    time.sleep(0.1)
                else:
                    raise AssertionError("private acceptance server startup deadline")
            yield Server(endpoint, blobs, log)
        finally:
            process.terminate()
            try:
                process.wait(timeout=30)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
        assert process.returncode == 0
