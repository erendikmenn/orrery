"""SdkEvaluateMachine: the LangSmith SDK's `evaluate()` against orrery (E7).

Spec: langsmith-compat 8 (evaluate and aevaluate); data-model 11; OpenAPI
`getExperiment`. The SDK (0.14.13, the version the contracts were read from) runs a
local target and two code evaluators over a dataset the sequence wrote, with
repetitions; nothing calls a model. The model predicts, from the examples alone, the
experiment's root runs (one per example and repetition, each referencing its example,
in the experiment project), the feedback on each (an exact-match boolean and a number)
and what `/api/v1/experiments/{id}` aggregates: run and error counts and the feedback
statistics per key. A seeded part of the examples makes the target raise, which the
SDK records as an errored run that the evaluators still score.
"""

import os
import time
from typing import Any

from .common import Context

DEADLINE_SECONDS = 60


def _clean_environment() -> None:
    # The SDK reads LANGSMITH_* and LANGCHAIN_*; nothing of a developer's may reach it.
    for name in list(os.environ):
        if name.startswith(("LANGSMITH_", "LANGCHAIN_")):
            del os.environ[name]


def double(value: int) -> int:
    return 2 * value


class SdkEvaluateMachine:
    name = "evaluate"
    spec = "langsmith-compat.md#8-evaluate-and-aevaluate"

    def __init__(self, context: Context):
        self.c = context
        self.examples: list[dict[str, Any]] = []

    def setup(self) -> None:
        self.c.setup(self.name)

    def step(self, action: dict[str, Any]) -> None:
        self.examples.append(action)
        self.c.hit("example-" + action["kind"])

    def finalize(self) -> None:
        import langsmith
        from langsmith import evaluate

        c = self.c
        if not self.examples:
            return
        _clean_environment()
        repetitions = 1 + c.seed % 2
        endpoint = str(c.client.base_url).rstrip("/")
        client = langsmith.Client(
            api_url=endpoint + "/langsmith",
            api_key=None,
            workspace_id=c.workspace,
            auto_batch_tracing=True,
        )
        try:
            dataset = client.create_dataset(f"oracle-sdk-{c.seed}")
            client.create_examples(
                dataset_id=dataset.id,
                examples=[
                    {
                        "inputs": {
                            "x": example["x"],
                            "fail": example["kind"] == "raise",
                        },
                        "outputs": {"y": double(example["x"]) + example["offset"]},
                    }
                    for example in self.examples
                ],
            )

            def target(inputs: dict[str, Any]) -> dict[str, Any]:
                if inputs["fail"]:
                    raise ValueError("oracle target failure")
                return {"y": double(int(inputs["x"]))}

            def exact(outputs: dict[str, Any], reference_outputs: dict[str, Any]) -> dict[str, Any]:
                return {"key": "exact", "score": outputs.get("y") == reference_outputs["y"]}

            def distance(
                outputs: dict[str, Any], reference_outputs: dict[str, Any]
            ) -> dict[str, Any]:
                given = outputs.get("y")
                score = abs(int(given) - int(reference_outputs["y"])) if given is not None else -1
                return {"key": "distance", "score": score}

            results = evaluate(
                target,
                data=dataset.name,
                evaluators=[exact, distance],
                experiment_prefix=f"oracle-sdk-{c.seed}",
                num_repetitions=repetitions,
                max_concurrency=0,
                client=client,
                blocking=True,
            )
            experiment = str(results.experiment_name)
            client.flush()
        finally:
            client.close()
        c.hit(f"repetitions-{repetitions}")
        projects = c.request("GET", "/api/v1/projects?limit=100")["items"]
        matching = [p for p in projects if p["name"] == experiment]
        c.check("one experiment project", 1, len(matching), 3)
        identity = matching[0]["id"]
        examples = c.request("GET", f"/langsmith/examples?dataset={dataset.id}&limit=100")
        by_inputs = {int(example["inputs"]["x"]): str(example["id"]) for example in examples}
        expected_runs: dict[str, int] = {}
        expected_exact: list[bool] = []
        expected_distance: list[int] = []
        errors = 0
        for example in self.examples:
            failed = example["kind"] == "raise"
            reference = double(example["x"]) + example["offset"]
            given = None if failed else double(example["x"])
            for _ in range(repetitions):
                expected_runs[by_inputs[example["x"]]] = (
                    expected_runs.get(by_inputs[example["x"]], 0) + 1
                )
                expected_exact.append(given == reference)
                expected_distance.append(abs(given - reference) if given is not None else -1)
                errors += failed
        deadline = time.monotonic() + DEADLINE_SECONDS
        while True:
            body = c.request("GET", "/api/v1/experiments/" + identity)
            aggregates = body["aggregates"]
            if (
                aggregates["run_count"] >= sum(expected_runs.values())
                or time.monotonic() > deadline
            ):
                break
            time.sleep(0.25)
        now = time.time()
        query = {
            "project_ids": [identity],
            "root_only": True,
            "limit": 100,
            "time_range": {
                "from": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(now - 3600)),
                "to": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(now + 3600)),
            },
        }
        page = c.request("POST", "/api/v1/runs/query", query)
        runs = page["items"]
        observed_runs: dict[str, int] = {}
        for run in runs:
            key = str(run.get("reference_example_id"))
            observed_runs[key] = observed_runs.get(key, 0) + 1
        c.check("one root run per example and repetition", expected_runs, observed_runs, 6)
        c.check(
            "errored target runs",
            errors,
            sum(run.get("status") == "error" for run in runs),
            6,
        )
        stats = aggregates["feedback_stats"]
        planned = sum(expected_runs.values())
        c.check(
            "experiment aggregates",
            {
                "runner": "sdk",
                "run_count": planned,
                "error_count": errors,
                "exact": {"n": planned, "avg": sum(expected_exact) / planned},
                "distance": {"n": planned, "avg": sum(expected_distance) / planned},
            },
            {
                "runner": body["runner"],
                "run_count": aggregates["run_count"],
                "error_count": aggregates["error_count"],
                "exact": {
                    "n": stats.get("exact", {}).get("n"),
                    "avg": stats.get("exact", {}).get("avg"),
                },
                "distance": {
                    "n": stats.get("distance", {}).get("n"),
                    "avg": stats.get("distance", {}).get("avg"),
                },
            },
            10,
        )
        c.check(
            "the experiment names its dataset",
            str(dataset.id),
            str(body["dataset_id"]),
            10,
        )
        # The SDK's own requests (examples, runs, feedback, the experiment) are not in
        # this context's log; the entry points they reach are named here.
        c.entry_points.update(("E7", "E6", "E1", "E5"))
        c.hit("evaluate-finished")

    @staticmethod
    def plan(c: Context, steps: int) -> list[dict[str, Any]]:
        count = 1 + c.seed % max(1, min(steps, 5))
        values = c.random.sample(range(1, 10_000), count)
        return [
            {
                "x": value,
                "offset": c.random.choice([0, 0, 1, -3]),
                "kind": "raise" if c.random.random() < 0.2 else "return",
            }
            for value in values
        ]
