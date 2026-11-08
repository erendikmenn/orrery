"""Execute one framework with no external egress and reconcile its emitted traces."""

import json
import os
import sys
import uuid

from .applications import APPS, ORDER_ID, STATUS
from .common import (
    RecordingClient,
    environment,
    protect_egress,
    reconcile_ls,
    reconcile_otlp,
    telemetry,
)
from .tripwire import started_clients


def main() -> None:
    endpoint, _, _ = environment()
    app = sys.argv[1]
    project = f"lab-{app}-{uuid.uuid4().hex[:12]}"
    attempts = protect_egress()
    client = RecordingClient(endpoint)
    provider, memory = telemetry(endpoint, project)
    answer = APPS[app](client, project, provider)
    assert STATUS in answer.lower(), ("application answer differs from fixture", STATUS, answer)
    provider.force_flush()
    runs = (
        reconcile_ls(endpoint, client)
        if app in ("langchain", "langgraph")
        else reconcile_otlp(endpoint, memory)
    )
    assert any(r["run_type"] == "llm" for r in runs)
    assert any(r["parent_run_id"] for r in runs)
    assert not attempts, "unexpected third-party application egress"
    provider.shutdown()
    client.close()
    if app == "crewai":
        started = started_clients(sys.modules)
        assert not started, ("the CrewAI run started a vector store client", started)
    with open(os.environ["ORRERY_LAB_RESULT"], "w") as out:
        json.dump(
            {
                "app": app,
                "project": project,
                "case": ORDER_ID,
                "answer": answer,
                "runs": runs,
                "producer_runs": client.ledger,
                "producer_spans": [
                    {"name": span.name, "attributes": dict(span.attributes or {})}
                    for span in memory.get_finished_spans()
                ],
                "egress_attempts": attempts,
            },
            out,
        )


if __name__ == "__main__":
    main()
