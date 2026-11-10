"""Seeds a real orrery for the api_v1_openapi target and writes Schemathesis' config.

Usage: seed.py <endpoint> <output.toml>; the workspace's key is read from the
environment (ORRERY_FUZZ_API_KEY), never written: the config names the
variable. The seeded ids become path parameters, so operations on an existing
resource run their handlers instead of answering 404.
"""

import json
import os
import sys
import urllib.error
import urllib.request
import uuid
from datetime import UTC, datetime
from typing import Any


class Seeder:
    def __init__(self, endpoint: str, key: str) -> None:
        self.endpoint = endpoint.rstrip("/")
        self.key = key

    def call(self, method: str, path: str, body: Any | None = None) -> Any:
        request = urllib.request.Request(  # noqa: S310
            self.endpoint + path,
            method=method,
            data=None if body is None else json.dumps(body).encode(),
            headers={"x-api-key": self.key, "content-type": "application/json"},
        )
        with urllib.request.urlopen(request, timeout=30) as response:  # noqa: S310
            text = response.read()
        return json.loads(text) if text else None

    def api(self, path: str, body: Any) -> Any:
        return self.call("POST", "/api/v1" + path, body)


def now() -> str:
    return datetime.now(UTC).isoformat().replace("+00:00", "Z")


def seed(seeder: Seeder) -> dict[str, str]:
    ids: dict[str, str] = {}
    workspaces = seeder.call("GET", "/api/v1/workspaces")
    ids["workspace_id"] = workspaces["items"][0]["id"]
    project = seeder.api("/projects", {"name": f"fuzz-{uuid.uuid4()}"})
    ids["project_id"] = project["id"]
    run_id = str(uuid.uuid7()) if hasattr(uuid, "uuid7") else str(uuid.uuid4())
    start = now()
    seeder.call(
        "POST",
        "/langsmith/runs",
        {
            "id": run_id,
            "trace_id": run_id,
            "name": "seeded",
            "run_type": "chain",
            "start_time": start,
            "end_time": start,
            "inputs": {"q": "seed"},
            "outputs": {"a": "seed"},
            "session_name": project["name"],
        },
    )
    ids["run_id"] = run_id
    ids["trace_id"] = run_id
    dataset = seeder.api("/datasets", {"name": f"fuzz-{uuid.uuid4()}"})
    ids["dataset_id"] = dataset["id"]
    examples = seeder.api(
        f"/datasets/{dataset['id']}/examples",
        {"examples": [{"inputs": {"q": "seed"}, "outputs": {"a": "seed"}}]},
    )
    ids["example_id"] = examples["example_ids"][0]
    feedback = seeder.api("/feedback", {"run_id": run_id, "key": "fuzz", "score": 1})
    ids["feedback_id"] = feedback["id"]
    evaluator = seeder.api(
        "/evaluators",
        {
            "name": f"fuzz-{uuid.uuid4()}",
            "kind": "code",
            "feedback_keys": ["k"],
            "config": {"source": "def evaluate(run, example):\n    return {'key': 'k', 'score': 1}\n"},
        },
    )
    ids["evaluator_id"] = evaluator["id"]
    rule = seeder.api(
        "/evaluator-rules",
        {
            "name": f"fuzz-{uuid.uuid4()}",
            "evaluator_id": evaluator["id"],
            "target_kind": "project",
            "project_id": project["id"],
        },
    )
    ids["rule_id"] = rule["id"]
    queue = seeder.api("/annotation-queues", {"name": f"fuzz-{uuid.uuid4()}"})
    ids["queue_id"] = queue["id"]
    return ids


def toml_of(ids: dict[str, str]) -> str:
    lines = ['headers = { "x-api-key" = "${ORRERY_FUZZ_API_KEY}" }', "", "[parameters]"]
    lines += [f'"path.{name}" = "{value}"' for name, value in sorted(ids.items())]
    return "\n".join(lines) + "\n"


def main() -> None:
    endpoint, output = sys.argv[1], sys.argv[2]
    key = os.environ["ORRERY_FUZZ_API_KEY"]
    try:
        ids = seed(Seeder(endpoint, key))
    except urllib.error.HTTPError as err:
        body = err.read(512).decode(errors="replace")
        sys.exit(f"seeding failed: {err.code} {err.url}: {body}")
    with open(output, "w", encoding="utf-8") as file:
        file.write(toml_of(ids))
    print(f"seeded {len(ids)} ids: {', '.join(sorted(ids))}")


if __name__ == "__main__":
    main()
