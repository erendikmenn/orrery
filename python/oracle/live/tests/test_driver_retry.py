"""A read the trace store could not answer in time is sent again after `Retry-After`."""

import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from orrery_oracle_live.drivers import Driver, retry_after

from orrery_oracle.ledger import decode


class Flaky(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    calls: dict[str, int] = {}  # noqa: RUF012

    def log_message(self, format, *args):
        pass

    def reply(self):
        size = int(self.headers.get("content-length", "0"))
        self.rfile.read(size)
        count = self.calls.get(self.path, 0)
        self.calls[self.path] = count + 1
        if count < 2:
            body = json.dumps({"error": {"code": "unavailable"}}).encode()
            self.send_response(503)
            self.send_header("retry-after", "0")
        else:
            body = b"{}"
            self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = reply
    do_POST = reply


def test_a_read_answered_503_is_sent_again_and_a_write_is_not(tmp_path):
    server = ThreadingHTTPServer(("127.0.0.1", 0), Flaky)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    driver = Driver(f"http://127.0.0.1:{server.server_port}", tmp_path / "ledger.jsonl", "t")
    try:
        assert driver.api("GET", "/api/v1/runs/x").status == 200
        assert driver.api("POST", "/api/v1/runs/query", body={}).status == 200
        assert driver.unavailable == 4
        # A write is never resent: its 503 is the answer.
        assert driver.api("POST", "/api/v1/projects", body={}).status == 503
        assert driver.unavailable == 4
    finally:
        driver.close()
        server.shutdown()
    records = list(decode((tmp_path / "ledger.jsonl").read_text()))
    attempts = sorted(
        (record.req, record.attempt, record.data["status"])
        for record in records
        if record.kind == "answer"
    )
    # Each resend is the next attempt of the same send, with its own answer.
    assert [a[1:] for a in attempts if a[2] == 200] == [(3, 200), (3, 200)]
    assert len({a[0] for a in attempts}) == 3


def test_only_whole_seconds_of_retry_after_up_to_five_are_waited():
    assert retry_after({"Retry-After": "1"}) == 1.0
    assert retry_after({"retry-after": "60"}) == 5.0
    assert retry_after({"retry-after": "Wed, 21 Oct 2015 07:28:00 GMT"}) is None
    assert retry_after({}) is None
