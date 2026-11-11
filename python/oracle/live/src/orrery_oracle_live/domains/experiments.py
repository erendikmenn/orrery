"""ExperimentMachine: orrery's runner end to end, against the fault stub (E10, D10).

Spec: ADR 0017; OpenAPI `createExperiment`, `ExperimentTarget`, `ExperimentProgress`,
`ExperimentAggregates`; data-model 3.2 (job run and feedback ids), 11. The runner, the
real eval worker and the LLM proxy do the work; the model predicts what each item ends
as from the dataset it wrote and the stub's behaviour, which it chose.

Each sequence writes a dataset of examples whose `q` input tells the stub what to do:
answer, answer only after a 429 (a transient failure: the job runs again), or refuse
with a 400 (a target error, which the run carries); an example without `q` is a target
error the worker finds before any call. It then runs an experiment with a code
evaluator and checks, once it finished within the deadline: the progress counts, each
item's target run (deterministic id, project, reference example, output or error, the
`llm` child's tokens), each run's feedback (deterministic id and score), the target
jobs' attempts and LLM calls, and the aggregates.
"""

import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any, ClassVar
from uuid import UUID

from orrery_oracle.model.ids import evaluator_run_id, feedback_id

from ..stack import BASE
from .common import Context

STUB_PORT = BASE + 850
MODEL = "oracle-stub-model"
KEY = "echo_len"
EVALUATOR = (
    "def evaluate(run, example):\n"
    '    out = (run.get("outputs") or {}).get("output") or ""\n'
    f'    return {{"key": "{KEY}", "score": len(out) % 7}}\n'
)
DEADLINE_SECONDS = 180


def reply(content: str) -> str:
    return "echo:" + content


def tokens(text: str) -> int:
    return len(text.split()) + 1


class _Stub(BaseHTTPRequestHandler):
    """OpenAI-compatible chat completions; the prompt names the fault (D10)."""

    protocol_version = "HTTP/1.1"
    seen: ClassVar[dict[str, int]] = {}
    lock = threading.Lock()

    def log_message(self, format: str, *args: Any) -> None:
        pass

    def answer(self, status: int, body: dict[str, Any]) -> None:
        payload = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(payload)))
        if status == 429:
            self.send_header("retry-after", "1")
        self.end_headers()
        self.wfile.write(payload)

    def do_POST(self) -> None:
        size = int(self.headers.get("content-length", "0"))
        request = json.loads(self.rfile.read(size) or b"{}")
        if self.path != "/v1/chat/completions":
            self.answer(404, {"error": {"message": "not found"}})
            return
        content = str(request["messages"][-1]["content"])
        if content.startswith("refuse"):
            self.answer(400, {"error": {"message": "refused by the stub"}})
            return
        if content.startswith("throttle"):
            # `throttle rN ...`: the first N calls with this content get a 429, one for
            # each repetition's job, whichever job makes them.
            budget = int(content.split()[1][1:])
            with self.lock:
                calls = self.seen.get(content, 0)
                self.seen[content] = calls + 1
            if calls < budget:
                self.answer(429, {"error": {"message": "slow down"}})
                return
        text = reply(content)
        self.answer(
            200,
            {
                "id": "stub",
                "object": "chat.completion",
                "model": request.get("model") or MODEL,
                "choices": [
                    {
                        "index": 0,
                        "finish_reason": "stop",
                        "message": {"role": "assistant", "content": text},
                    }
                ],
                "usage": {
                    "prompt_tokens": tokens(content),
                    "completion_tokens": tokens(text),
                    "total_tokens": tokens(content) + tokens(text),
                },
            },
        )


_SERVER: ThreadingHTTPServer | None = None
_SERVER_LOCK = threading.Lock()


def stub() -> str:
    """The process's fault stub on the lane's loopback port (an allowlisted host)."""
    global _SERVER
    with _SERVER_LOCK:
        if _SERVER is None:
            _SERVER = ThreadingHTTPServer(("127.0.0.1", STUB_PORT), _Stub)
            _SERVER.daemon_threads = True
            threading.Thread(target=_SERVER.serve_forever, daemon=True).start()
    return f"http://127.0.0.1:{STUB_PORT}/v1"


class ExperimentMachine:
    name = "experiment"
    spec = "adr/0017-orrery-s-experiment-runner.md"

    def __init__(self, context: Context):
        self.c = context
        self.examples: list[dict[str, Any]] = []

    def setup(self) -> None:
        c = self.c
        c.setup(self.name)
        self.credential = c.request(
            "POST",
            "/api/v1/provider-credentials",
            {
                "name": "oracle-stub",
                "base_url": stub(),
                "api_key": "sk-oracle-stub-not-a-secret",
            },
            status=201,
        )["id"]
        self.evaluator = c.request(
            "POST",
            "/api/v1/evaluators",
            {
                "name": "oracle-echo",
                "kind": "code",
                "feedback_keys": [KEY],
                "config": {
                    "timeout_seconds": 30,
                    "memory_mb": 512,
                    "source": EVALUATOR,
                },
            },
            status=201,
        )["id"]
        self.dataset = c.request("POST", "/api/v1/datasets", {"name": "oracle-runner"}, status=201)[
            "id"
        ]

    def step(self, action: dict[str, Any]) -> None:
        """One example; its `q` names the stub's behaviour (or is missing)."""
        c = self.c
        index = len(self.examples)
        example_id = str(UUID(int=(c.seed << 40) + index + 1))
        behaviour = action["behaviour"]
        inputs: dict[str, Any] = {"other": index}
        if behaviour != "missing":
            inputs["q"] = f"{behaviour} r{self.repetitions()} {c.seed} {index} {action['text']}"
        c.request(
            "POST",
            f"/api/v1/datasets/{self.dataset}/examples",
            {"examples": [{"id": example_id, "inputs": inputs}]},
            status=201,
        )
        self.examples.append({"id": example_id, "behaviour": behaviour, "inputs": inputs})
        c.hit("example-" + behaviour)

    def repetitions(self) -> int:
        return 1 + self.c.seed % 2

    def finalize(self) -> None:
        c = self.c
        if not self.examples:
            return
        repetitions = self.repetitions()
        concurrency = 1 + c.seed % 3
        experiment = c.request(
            "POST",
            "/api/v1/experiments",
            {
                "name": f"oracle-runner-{c.seed}",
                "dataset_id": self.dataset,
                "target": {
                    "kind": "chat_completion",
                    "provider_credential_id": self.credential,
                    "model": MODEL,
                    "messages": [{"role": "user", "content": "{{inputs.q}}"}],
                    "max_tokens": 16,
                },
                "evaluator_ids": [self.evaluator],
                "repetitions": repetitions,
                "max_concurrency": concurrency,
            },
            status=202,
        )
        identity = experiment["id"]
        planned = len(self.examples) * repetitions
        c.check("planned runs", planned, experiment["progress"]["planned_runs"], 11)
        c.hit(f"repetitions-{repetitions}")
        c.hit(f"concurrency-{concurrency}")
        deadline = time.monotonic() + DEADLINE_SECONDS
        window_ok = True
        while True:
            experiment = c.request("GET", "/api/v1/experiments/" + identity)
            progress = experiment["progress"]
            active = progress["targets"]["queued"] + progress["targets"]["leased"]
            window_ok = window_ok and active <= concurrency
            if progress["state"] != "running" or time.monotonic() > deadline:
                break
            time.sleep(0.25)
        c.check("never more target jobs than max_concurrency", True, window_ok, 11)
        c.check("finished within the deadline", "finished", progress["state"], 11)
        zero = {"queued": 0, "leased": 0, "failed": 0, "cancelled": 0}
        c.check(
            "progress counts",
            {
                "planned_runs": planned,
                "pending_runs": 0,
                "targets": {**zero, "succeeded": planned},
                "evaluations": {**zero, "succeeded": planned},
            },
            {
                key: progress[key]
                for key in ("planned_runs", "pending_runs", "targets", "evaluations")
            },
            11,
        )
        c.check(
            "status and runner",
            ["finished", "orrery"],
            [experiment["status"], experiment["runner"]],
        )
        jobs = c.request(
            "GET",
            f"/api/v1/jobs?experiment_id={identity}&kind=run_experiment_target&limit=100",
        )["items"]
        by_key = {job["idempotency_key"]: job for job in jobs}
        prompt = completion = errors = 0
        scores: list[int] = []
        for example in self.examples:
            behaviour = example["behaviour"]
            keys = [
                f"experiment:{identity}:example:{example['id']}:rep:{n}"
                for n in range(1, repetitions + 1)
            ]
            # Each 429 costs its job one attempt, whichever job of the example drew it.
            c.check(
                "attempts of the example's target jobs",
                repetitions * (2 if behaviour == "throttle" else 1),
                sum(int(by_key.get(key, {}).get("attempts") or 0) for key in keys),
                11,
            )
            for repetition in range(1, repetitions + 1):
                key = f"experiment:{identity}:example:{example['id']}:rep:{repetition}"
                run_id = str(evaluator_run_id(key))
                job = by_key.get(key, {})
                failed = behaviour in ("refuse", "missing")
                expected_job: dict[str, Any] = {
                    "status": "succeeded",
                    "run_id": run_id,
                    "error": failed,
                }
                observed_job: dict[str, Any] = {
                    "status": job.get("status"),
                    "run_id": (job.get("result") or {}).get("run_id"),
                    "error": bool((job.get("result") or {}).get("error")),
                }
                # Whether a refused or throttled call counts in `llm_calls` is not stated;
                # an answered call is one, and a missing variable makes none (ADR 0017).
                if behaviour in ("answer", "missing"):
                    expected_job["llm_calls"] = 1 if behaviour == "answer" else 0
                    observed_job["llm_calls"] = (job.get("usage") or {}).get("llm_calls")
                c.check("target job", expected_job, observed_job, 11)
                run = c.request("GET", f"/api/v1/runs/{run_id}?trace_id={run_id}")
                content = reply(example["inputs"].get("q", ""))
                expected_run: dict[str, Any] = {
                    "project_id": identity,
                    "trace_id": run_id,
                    "reference_example_id": example["id"],
                    "status": "error" if failed else "success",
                    "has_error": failed,
                }
                observed_run: dict[str, Any] = {
                    "project_id": run.get("project_id"),
                    "trace_id": run.get("trace_id"),
                    "reference_example_id": run.get("reference_example_id"),
                    "status": run.get("status"),
                    "has_error": run.get("error") is not None,
                }
                if not failed:
                    expected_run["outputs"] = {
                        "offloaded": False,
                        "value": {"output": content},
                    }
                    observed_run["outputs"] = run.get("outputs")
                c.check("target run", expected_run, observed_run, 12)
                if behaviour in ("answer", "throttle"):
                    prompt += tokens(example["inputs"]["q"])
                    completion += tokens(content)
                    c.check(
                        "the call's tokens roll up to the target run",
                        [tokens(example["inputs"]["q"]), tokens(content)],
                        [run.get("prompt_tokens"), run.get("completion_tokens")],
                        12,
                    )
                errors += failed
                score = 0 if failed else len(content) % 7
                scores.append(score)
                evaluation = f"experiment:{identity}:run:{run_id}:evaluator:{self.evaluator}"
                feedback = c.request("GET", f"/api/v1/feedback?run_id={run_id}")["items"]
                c.check(
                    "evaluator feedback",
                    [[str(feedback_id(evaluation, KEY)), KEY, score]],
                    [[entry["id"], entry["key"], entry["score"]] for entry in feedback],
                    12,
                )
        aggregates = experiment["aggregates"]
        stats = aggregates["feedback_stats"].get(KEY, {})
        c.check(
            "aggregates",
            {
                "run_count": planned,
                "error_count": errors,
                "prompt_tokens": prompt,
                "completion_tokens": completion,
                "total_cost": None,
                "n": planned,
                "avg": sum(scores) / len(scores),
            },
            {
                "run_count": aggregates["run_count"],
                "error_count": aggregates["error_count"],
                "prompt_tokens": aggregates["prompt_tokens"],
                "completion_tokens": aggregates["completion_tokens"],
                "total_cost": aggregates["total_cost"],
                "n": stats.get("n"),
                "avg": stats.get("avg"),
            },
            10,
        )
        c.hit("experiment-finished")

    @staticmethod
    def plan(c: Context, steps: int) -> list[dict[str, Any]]:
        count = 1 + c.seed % max(1, min(steps, 6))
        return [
            {
                "behaviour": c.random.choice(["answer", "answer", "throttle", "refuse", "missing"]),
                "text": c.random.choice(["plain", "İı Şğ", "日本", "x" * 40]),
            }
            for _ in range(count)
        ]
