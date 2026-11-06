"""Named scenarios that need their own processes: FB-14, DS-11, RL-12, RN-03, RN-06."""

from __future__ import annotations

import datetime as dt
import itertools
import signal
import sys
import threading
import time
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

import httpx
import pytest

from security.stack import Tenant, timestamp, uid
from security.test_limits import run_body
from security.topology import Process, Topology, headers


@pytest.fixture
def topology(request: pytest.FixtureRequest) -> Iterator[Topology]:
    if not request.config.getoption("--security-live"):
        pytest.skip("live security lane: just security live")
    service = Topology(port_offset=450)
    try:
        service.create_stores()
        yield service
    finally:
        service.close()


def post_run(ingest: Process, tenant: Tenant, http: httpx.Client, run: dict[str, Any]) -> None:
    response = http.post(ingest.url + "/langsmith/runs", json=run, headers=headers(tenant))
    assert response.status_code == 202


def test_fb14_one_feedback_id_changed_through_two_processes_converges_and_deletes_whole(
    topology: Topology,
) -> None:
    first = topology.spawn("api", migrate=True)
    second = topology.spawn("api")
    ingest = topology.spawn("ingest")
    tenant = topology.tenant("feedback")
    run = {**run_body(), "end_time": timestamp()}
    with httpx.Client(timeout=30, trust_env=False) as http:
        post_run(ingest, tenant, http, run)
        feedback = http.post(
            first.url + "/langsmith/feedback",
            json={"id": uid(), "run_id": run["id"], "key": "shared", "score": 0},
            headers=headers(tenant),
        )
        assert feedback.status_code == 200, feedback.text[:200]
        identifier = feedback.json()["id"]

        def change(index: int) -> int:
            process = (first, second)[index % 2]
            answer = httpx.patch(
                f"{process.url}/langsmith/feedback/{identifier}",
                json={"score": index, "comment": f"writer {index}"},
                headers=headers(tenant),
                timeout=30,
            )
            return answer.status_code

        with ThreadPoolExecutor(max_workers=8) as pool:
            statuses = list(pool.map(change, range(1, 25)))
        assert set(statuses) == {200}, statuses
        reads = [
            http.get(f"{p.url}/api/v1/feedback/{identifier}", headers=headers(tenant)).json()
            for p in (first, second)
        ]
        assert reads[0] == reads[1]
        assert reads[0]["comment"] == f"writer {int(reads[0]['score'])}"
        assert 1 <= reads[0]["score"] <= 24
        [newest] = topology.ch(
            "SELECT score FROM feedback_v2 "
            f"WHERE id='{identifier}' ORDER BY version DESC LIMIT 1 FORMAT JSONEachRow"
        )
        assert reads[0]["score"] == newest["score"]
        # Writes that follow one another: the last one wins, read through either process.
        for score in (31, 32, 33):
            assert change(score) == 200
            for process in (first, second):
                read = http.get(
                    f"{process.url}/api/v1/feedback/{identifier}", headers=headers(tenant)
                ).json()
                assert read["score"] == score
        deleted = http.delete(
            f"{second.url}/langsmith/feedback/{identifier}", headers=headers(tenant)
        )
        assert deleted.status_code == 200
        for process in (first, second):
            gone = http.get(f"{process.url}/api/v1/feedback/{identifier}", headers=headers(tenant))
            assert gone.status_code == 404
        listed = http.get(
            first.url + "/api/v1/feedback", params={"run_id": run["id"]}, headers=headers(tenant)
        )
        assert [item for item in listed.json()["items"] if item["id"] == identifier] == []


def test_ds11_writers_on_two_processes_get_strictly_ordered_versions(topology: Topology) -> None:
    first = topology.spawn("api", migrate=True)
    second = topology.spawn("api")
    tenant = topology.tenant("datasets")
    with httpx.Client(timeout=30, trust_env=False) as http:
        created = http.post(
            first.url + "/api/v1/datasets", json={"name": uid()}, headers=headers(tenant)
        )
        assert created.status_code == 201
        dataset = created.json()["id"]

        def write(index: int) -> tuple[int, int]:
            process = (first, second)[index % 2]
            answer = httpx.post(
                f"{process.url}/api/v1/datasets/{dataset}/examples",
                json={"examples": [{"inputs": {"writer": index}}]},
                headers=headers(tenant),
                timeout=30,
            )
            return answer.status_code, answer.json().get("version", 0)

        with ThreadPoolExecutor(max_workers=8) as pool:
            results = list(pool.map(write, range(16)))
        assert {status for status, _ in results} == {201}
        versions = sorted(version for _, version in results)
        assert versions == list(range(1, 17))
        listed = http.get(
            f"{first.url}/langsmith/datasets/{dataset}/versions", headers=headers(tenant)
        )
        times = sorted(
            dt.datetime.fromisoformat(item["as_of"].replace("Z", "+00:00"))
            for item in listed.json()
        )
        assert len(times) == 16
        gaps = [later - earlier for earlier, later in itertools.pairwise(times)]
        assert min(gaps) >= dt.timedelta(milliseconds=1)


def test_rl12_killing_the_scheduler_leader_loses_and_doubles_no_rule_job(
    topology: Topology,
) -> None:
    api = topology.spawn("api", migrate=True)
    ingest = topology.spawn("ingest")
    tenant = topology.tenant("rules")
    project_name = "rl12-" + uid()
    workers = [topology.spawn("worker"), topology.spawn("worker")]
    written: list[str] = []
    with httpx.Client(timeout=30, trust_env=False) as http:
        project = http.post(
            api.url + "/api/v1/projects", json={"name": project_name}, headers=headers(tenant)
        ).json()
        evaluator = http.post(
            api.url + "/api/v1/evaluators",
            json={
                "name": uid(),
                "kind": "code",
                "feedback_keys": ["score"],
                "config": {"source": "def evaluate(run, example): return {}"},
            },
            headers=headers(tenant),
        ).json()
        rule = http.post(
            api.url + "/api/v1/evaluator-rules",
            json={
                "name": uid(),
                "evaluator_id": evaluator["id"],
                "target_kind": "project",
                "project_id": project["id"],
                "grace_seconds": 0,
            },
            headers=headers(tenant),
        )
        assert rule.status_code == 201, rule.text[:200]
        rule_id = rule.json()["id"]

        def jobs() -> list[str]:
            answer = topology.sql(
                "SELECT coalesce(json_agg(payload->'run'->>'id'), '[]') FROM jobs "
                f"WHERE rule_id='{rule_id}'"
            )
            return list(answer)

        def write(count: int) -> None:
            for _ in range(count):
                run = {
                    **run_body(),
                    "session_name": project_name,
                    "end_time": timestamp(),
                }
                post_run(ingest, tenant, http, run)
                written.append(run["id"])

        write(20)
        deadline = time.monotonic() + 30
        while not jobs():
            assert time.monotonic() < deadline, "no scheduler tick produced a job"
            time.sleep(0.05)
        # Whichever one leads, both die in turn around a tick.
        assert topology.stop(workers[0], signal.SIGKILL) == -signal.SIGKILL
        write(20)
        workers[0] = topology.restart(workers[0])
        assert topology.stop(workers[1], signal.SIGKILL) == -signal.SIGKILL
        write(20)
        # A scan cut short by the kill is repaired by the settle pass, 120 s behind.
        deadline = time.monotonic() + 150
        while len(set(jobs())) < len(written):
            assert time.monotonic() < deadline, (len(set(jobs())), len(written))
            time.sleep(0.2)
        time.sleep(3)
        enqueued = jobs()
        assert sorted(enqueued) == sorted(written)


class Refusing(BaseHTTPRequestHandler):
    def log_message(self, format: str, *args: object) -> None:
        pass

    def do_POST(self) -> None:
        self.rfile.read(int(self.headers.get("content-length") or 0))
        server = self.server
        assert isinstance(server, Provider)
        server.calls += 1
        body = b'{"error":{"message":"refused by the stub"}}'
        self.send_response(400)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class Provider(ThreadingHTTPServer):
    calls = 0


class EvaluatorAfterRefusal(Exception):
    """The one failure RN-03's xfail covers: the rest of the test must keep passing."""


@pytest.mark.xfail(
    strict=True,
    raises=EvaluatorAfterRefusal,
    reason="RN-03 finding, expires 2027-06-01: the catalog wants no evaluator job after a "
    "refused target, RunExperimentTargetResult says completion always enqueues them",
)
def test_rn03_a_refused_target_is_an_error_run_and_starts_no_evaluator(topology: Topology) -> None:
    port = topology.next_port
    topology.next_port += 2
    provider = Provider(("127.0.0.1", port), Refusing)
    thread = threading.Thread(target=provider.serve_forever, daemon=True)
    thread.start()
    process = topology.spawn(
        "all",
        migrate=True,
        auth="local",
        env={
            "ORRERY_LLM_ALLOWED_HOSTS": "127.0.0.1",
            "ORRERY_WORKER_COMMAND": f"exec {sys.executable} -m orrery_worker",
        },
    )
    try:
        with httpx.Client(base_url=process.url, timeout=30, trust_env=False) as http:
            credential = http.post(
                "/api/v1/provider-credentials",
                json={
                    "name": uid(),
                    "base_url": f"http://127.0.0.1:{port}/v1",
                    "api_key": "fake-refused",
                    "default_model": "stub",
                },
            ).json()
            evaluator = http.post(
                "/api/v1/evaluators",
                json={
                    "name": uid(),
                    "kind": "code",
                    "feedback_keys": ["score"],
                    "config": {"source": "def evaluate(run, example): return {'score': 1}"},
                },
            ).json()
            dataset = http.post("/api/v1/datasets", json={"name": uid()}).json()["id"]
            examples = http.post(
                f"/api/v1/datasets/{dataset}/examples",
                json={"examples": [{"inputs": {"q": "x"}}]},
            )
            assert examples.status_code == 201
            created = http.post(
                "/api/v1/experiments",
                json={
                    "dataset_id": dataset,
                    "name": uid(),
                    "evaluator_ids": [evaluator["id"]],
                    "target": {
                        "kind": "chat_completion",
                        "provider_credential_id": credential["id"],
                        "model": "stub",
                        "messages": [{"role": "user", "content": "{{inputs.q}}"}],
                    },
                },
            )
            assert created.status_code == 202, created.text[:200]
            experiment = created.json()["id"]
            deadline = time.monotonic() + 60
            while True:
                progress = http.get(f"/api/v1/experiments/{experiment}").json()["progress"]
                if progress["targets"]["failed"] or progress["targets"]["succeeded"]:
                    break
                assert time.monotonic() < deadline, progress
                time.sleep(0.2)
            # A refusal completes the target: the run carries the error.
            assert progress["targets"] == {**progress["targets"], "failed": 0, "succeeded": 1}
            assert provider.calls >= 1
            compared = http.post(
                "/api/v1/experiments/compare", json={"experiment_ids": [experiment]}
            ).json()
            [run] = compared["rows"][0]["results"][experiment]
            assert run["status"] == "error"
            assert "400" in run["error_preview"]
            time.sleep(2)  # A few runner ticks.
            evaluations = int(topology.sql("SELECT count(*) FROM jobs WHERE kind='evaluate_run'"))
            if evaluations:
                raise EvaluatorAfterRefusal("catalog RN-03; api/openapi.yaml says it evaluates")
    finally:
        provider.shutdown()
        provider.server_close()
        thread.join(timeout=5)


def test_rn06_completing_a_target_twice_adds_no_evaluator_job(topology: Topology) -> None:
    api = topology.spawn("api", migrate=True)
    ingest = topology.spawn("ingest")
    tenant = topology.tenant("runner")
    topology.spawn("worker")
    token = topology.admin("create-worker-token", "--name", "rn06")["token"]
    with httpx.Client(timeout=30, trust_env=False) as http:
        base = api.url + "/api/v1"
        auth = headers(tenant)
        credential = http.post(
            base + "/provider-credentials",
            json={
                "name": uid(),
                "base_url": "https://provider.invalid/v1",
                "api_key": "fake-unused",
                "default_model": "fake",
            },
            headers=auth,
        ).json()
        evaluator = http.post(
            base + "/evaluators",
            json={
                "name": uid(),
                "kind": "code",
                "feedback_keys": ["score"],
                "config": {"source": "def evaluate(run, example): return {'score': 1}"},
            },
            headers=auth,
        ).json()
        dataset = http.post(base + "/datasets", json={"name": uid()}, headers=auth).json()["id"]
        written = http.post(
            f"{base}/datasets/{dataset}/examples",
            json={"examples": [{"inputs": {"q": "x"}}]},
            headers=auth,
        )
        assert written.status_code == 201
        created = http.post(
            base + "/experiments",
            json={
                "dataset_id": dataset,
                "name": uid(),
                "evaluator_ids": [evaluator["id"]],
                "target": {
                    "kind": "chat_completion",
                    "provider_credential_id": credential["id"],
                    "model": "fake",
                    "messages": [{"role": "user", "content": "{{inputs.q}}"}],
                },
            },
            headers=auth,
        )
        assert created.status_code == 202, created.text[:200]
        experiment = created.json()["id"]
        lease = {"worker_id": "rn06", "kinds": ["run_experiment_target"], "wait_seconds": 5}
        deadline = time.monotonic() + 30
        while True:
            leased = http.post(
                base + "/worker/jobs/lease", json=lease, headers={"x-api-key": token}, timeout=15
            )
            assert leased.status_code == 200
            if leased.json()["jobs"]:
                break
            assert time.monotonic() < deadline, "the runner enqueued no target"
        [job] = leased.json()["jobs"]
        identifier = job["payload"]["run_id"]
        start = dt.datetime.now(dt.UTC) - dt.timedelta(seconds=2)
        run = {
            **run_body(),
            "id": identifier,
            "trace_id": identifier,
            "dotted_order": start.strftime("%Y%m%dT%H%M%S%fZ") + identifier,
            "start_time": start.isoformat().replace("+00:00", "Z"),
            "session_id": experiment,
            "reference_example_id": job["payload"]["example"]["id"],
            "end_time": timestamp(),
        }
        run.pop("session_name")
        post_run(ingest, tenant, http, run)
        body = {"worker_id": "rn06", "attempt": job["attempts"], "result": {"run_id": identifier}}
        path = f"{base}/worker/jobs/{job['id']}/complete"
        first = http.post(path, json=body, headers={"x-api-key": token})
        assert first.status_code == 200, first.text[:200]
        second = http.post(path, json=body, headers={"x-api-key": token})
        assert second.status_code == 409

        def evaluations() -> int:
            return int(topology.sql("SELECT count(*) FROM jobs WHERE kind='evaluate_run'"))

        deadline = time.monotonic() + 30
        while not evaluations():
            assert time.monotonic() < deadline, "the completed target started no evaluator"
            time.sleep(0.2)
        time.sleep(4)  # Runner ticks after the duplicate report.
        assert evaluations() == 1
