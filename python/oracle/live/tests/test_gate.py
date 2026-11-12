"""The replay gate's expectation and the runner's fault stub, offline."""

import gzip
import json
import threading
from http.server import ThreadingHTTPServer

import httpx
from orrery_oracle_live.domains.experiments import _Stub, reply, tokens
from orrery_oracle_live.replay_gate import comparable, expectation, total, tracing_sequences

BLAKE = "a" * 64


def line(**row):
    return json.dumps(row, sort_keys=True, separators=(",", ":"))


def test_a_payload_pointer_compares_by_size_and_digest_only():
    live = line(
        run_id="r",
        outputs_ref=f"orrery-blob:v1:70:{BLAKE}:payloads/w/r/e/outputs.json.zst",
    )
    fresh = line(
        run_id="r",
        outputs_ref=f"orrery-blob:v1:70:{BLAKE}:replays/x/payloads/w/r/e/outputs.json.zst",
    )
    assert comparable(live) == comparable(fresh)
    other = line(
        run_id="r",
        outputs_ref=f"orrery-blob:v1:71:{BLAKE}:payloads/w/r/e/outputs.json.zst",
    )
    assert comparable(other) != comparable(live)
    assert json.loads(comparable(line(run_id="r", inputs_ref=None)))["inputs_ref"] is None


def test_replay_counts_sum_per_reason():
    assert total([1, 2, None]) == 3
    assert total([{"project deleted since": 2}, {}, {"project deleted since": 1, "x": 4}]) == {
        "project deleted since": 3,
        "x": 4,
    }


def test_the_expectation_drops_deleted_projects_and_keeps_renamed_ones():
    known = {
        "kept": ("campaign-0", False),
        "gone": ("life-1", True),
        "renamed": ("life-2-renamed", False),
        "successor": ("life-2", False),
        "lonely": ("life-3-renamed", False),
    }
    rows = [
        line(run_id="a", project_id="kept", name="run-0", run_type="chain"),
        line(run_id="b", project_id="gone", name="before", run_type="chain"),
        line(run_id="c", project_id="renamed", name="before", run_type="chain"),
        line(run_id="d", project_id="successor", name="after", run_type="chain"),
        line(run_id="e", project_id="lonely", name="before", run_type="chain"),
    ]
    live = {
        "run_events": rows,
        "feedback_v2": [line(id="f", run_id="b")],
        "run_attachments": [],
        "runs_merged": rows,
    }
    expected, changed = expectation(live, known)
    projects = {
        json.loads(row)["run_id"]: json.loads(row)["project_id"] for row in expected["run_events"]
    }
    # Deleted: refused; renamed, with a successor or alone: where live ingest wrote it.
    assert projects == {"a": "kept", "c": "renamed", "d": "successor", "e": "lonely"}
    assert changed == {"b"}
    # Feedback survives a replay that omits its run (data-model 12.1 row 17).
    assert expected["feedback_v2"] == live["feedback_v2"]


def test_the_fault_stub_answers_throttles_and_refuses():
    server = ThreadingHTTPServer(("127.0.0.1", 0), _Stub)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    url = f"http://127.0.0.1:{server.server_port}/v1/chat/completions"

    def call(content):
        return httpx.post(
            url, json={"model": "m", "messages": [{"role": "user", "content": content}]}
        )

    try:
        answer = call("answer r1 7 0 plain")
        assert answer.status_code == 200
        body = answer.json()
        assert body["choices"][0]["message"]["content"] == reply("answer r1 7 0 plain")
        assert body["usage"]["prompt_tokens"] == tokens("answer r1 7 0 plain")
        # Two repetitions: the first two calls with this content are throttled.
        statuses = [call("throttle r2 7 1 x").status_code for _ in range(3)]
        assert statuses == [429, 429, 200]
        assert call("refuse r1 7 2 x").status_code == 400
    finally:
        server.shutdown()


def test_a_compressed_ledger_is_read_like_a_plain_one(tmp_path):
    def record(path, workspace):
        return json.dumps({"kind": "request", "data": {"path": path, "workspace": workspace}})

    lines = [
        record("/api/v1/workspaces", ""),
        record("/api/v1/projects", "w1"),
        record("/langsmith/runs", "w1"),
        record("/api/v1/projects", "w2"),
    ]
    plain = tmp_path / "run-00000/sequence-0001"
    packed = tmp_path / "run-00000/sequence-0002"
    setup = tmp_path / "run-00000/sequence-0003"
    for directory in (plain, packed, setup):
        directory.mkdir(parents=True)
    (plain / "ledger.jsonl").write_text("\n".join(lines) + "\n")
    (packed / "ledger.jsonl.gz").write_bytes(gzip.compress(("\n".join(lines) + "\n").encode()))
    (setup / "ledger.jsonl").write_text(record("/api/v1/projects", "w3") + "\n")
    found = dict(tracing_sequences(tmp_path))
    # A sequence that sent only its setup did not complete.
    assert found == {str(plain): ["w1", "w2"], str(packed): ["w1", "w2"]}
