"""Read-only domain snapshots and feedback archive conservation.

The physical adapter is pinned separately from semantic model predictions.
Spec: data-model sections 8.4, 10, 11, 12; architecture section 15.
"""

import base64
import json
import os
import re
from typing import Any
from uuid import UUID

from orrery_oracle.model.events import timestamp_us

from ..probes import Probes
from .common import Context
from .companions import (
    MULTIPART_PATH,
    ArchivedWrite,
    multipart_feedback,
    multipart_operations,
    record_version,
    refused_positions,
)


def feedback_rows(c: Context, probes: Probes, workspace: str | None = None) -> list[Any]:
    """Select maximum versions independently; FINAL can hide deletion markers."""
    latest: dict[str, Any] = {}
    versions: dict[tuple[str, int], Any] = {}
    for row in probes.clickhouse("domain_feedback", workspace=workspace or c.workspace):
        identity = str(row["id"])
        version = int(str(row["version"]))
        pair = (identity, version)
        if pair in versions:
            c.check("same feedback version has identical content", versions[pair], row, 3)
        versions[pair] = row
        if identity not in latest or version > latest[identity]["version"]:
            latest[identity] = row
    return [latest[identity] for identity in sorted(latest)]


def metadata(c: Context, probes: Probes, machine: Any) -> None:
    snapshot = json.loads(str(probes.postgres("domain_metadata", UUID(c.workspace))[0]["snapshot"]))
    name = machine.name
    if name == "feedback":
        c.check(
            "SQL feedback config",
            [{"key": "quality", "config": machine.model.configs["quality"]}],
            [
                {
                    "key": row["key"],
                    "config": {
                        key: row["config"][key] for key in machine.model.configs[row["key"]]
                    },
                }
                for row in snapshot["configs"]
            ],
            5,
        )
        rows = feedback_rows(c, probes)
        expected = {
            identity: {
                "id": identity,
                "workspace_id": c.workspace,
                "project_id": c.project,
                "run_id": c.run_id,
                "key": row["key"],
                "score": row.get("score"),
                "value": row.get("value"),
                "comment": row.get("comment"),
                "is_deleted": int(identity in machine.model.deleted),
            }
            for identity, row in machine.model.rows.items()
        }
        c.check(
            "SQL feedback identity set", sorted(expected), sorted(str(row["id"]) for row in rows), 3
        )
        actual = {}
        for row in rows:
            item = {key: row[key] for key in expected[str(row["id"])]}
            if row["score_is_bool"] and row["score"] is not None:
                item["score"] = bool(row["score"])
            item["value"] = json.loads(str(row["value"])) if row["value"] is not None else None
            actual[str(row["id"])] = item
            identity = str(row["id"])
            original = timestamp_us(machine.model.rows[identity]["created_at"])
            stored = timestamp_us(str(row["created_at"]))
            if identity in machine.recreated:
                c.known_check("F-007", "SQL recreated created_at", original, stored, 3)
            else:
                c.check("SQL immutable feedback created_at", original, stored, 3)
        c.check("SQL feedback final rows and tombstones", expected, actual, 3)
    elif name == "dataset":
        model = machine.model
        c.check(
            "SQL dataset count and version",
            [
                {
                    "id": machine.dataset,
                    "latest_version": len(model.snapshots) - 1,
                    "example_count": len(model.read()),
                }
            ],
            snapshot["datasets"],
            5,
        )
        c.check(
            "SQL dataset versions",
            list(range(1, len(model.snapshots))),
            [r["version"] for r in snapshot["versions"]],
            5,
        )
        for version in range(1, len(model.snapshots)):
            revisions = [
                r
                for r in snapshot["revisions"]
                if r["from"] <= version and (r["to"] is None or version < r["to"])
            ]
            actual = {
                r["id"]: {
                    "inputs": json.loads(r["inputs"]),
                    "outputs": json.loads(r["outputs"]),
                    "metadata": r["metadata"],
                    "splits": r["splits"],
                }
                for r in revisions
            }
            expected = {
                identity: {key: row[key] for key in ("inputs", "outputs", "metadata", "splits")}
                for identity, row in model.read(version).items()
            }
            c.check("SQL immutable example revision " + str(version), expected, actual, 5)
    elif name == "queue":
        row = next(r for r in snapshot["jobs"] if r["id"] == machine.job["id"])
        c.check(
            "SQL job state and lease material",
            {
                "status": machine.model.status,
                "attempts": machine.model.attempts,
                "max_attempts": machine.model.max_attempts,
                "key_present": machine.model.status == "leased",
            },
            {key: row[key] for key in ("status", "attempts", "max_attempts", "key_present")},
            5,
        )
    elif name == "rule":
        c.check(
            "SQL rule job identity and terminal result",
            sorted(machine.job_ids),
            sorted(
                r["id"]
                for r in snapshot["jobs"]
                if r["status"] == "succeeded" and not r["key_present"]
            ),
            5,
        )
        c.check(
            "SQL unique job idempotency keys",
            len(snapshot["jobs"]),
            len({r["idempotency_key"] for r in snapshot["jobs"]}),
            5,
        )
    elif name == "annotation":
        c.check(
            "SQL annotation item states",
            machine.model.states,
            {row["id"]: row["status"] for row in snapshot["items"]},
            5,
        )
    elif name == "tenancy":
        for tenant in machine.tenants:
            scoped = json.loads(
                str(probes.postgres("domain_metadata", UUID(tenant["workspace"]))[0]["snapshot"])
            )
            c.check(
                "SQL tenant dataset identity",
                [tenant["dataset"]],
                [row["id"] for row in scoped["datasets"]],
                5,
            )
            feedback = feedback_rows(c, probes, tenant["workspace"])
            c.check(
                "SQL reused feedback id remains tenant scoped",
                [[tenant["feedback"], tenant["canary"]]],
                [[row["id"], json.loads(str(row["value"]))] for row in feedback],
                3,
            )
    c.hit("read-only-sql-" + name)


COMPANION_PATH = "/internal/feedback-materialization"


def feedback_archive(
    c: Context, probes: Probes, configs: dict[str, Any] | None = None
) -> list[ArchivedWrite]:
    """Conservation of a workspace's feedback writes; returns each with its records."""
    records = probes.archives(c.workspace)
    archived: list[ArchivedWrite] = []
    roles = {row["role"] for row in c.log if row["role"] and row["role"] in os.environ}
    c.check(
        "archive excludes active credential values",
        False,
        any(os.environ[role].encode() in record.body for role in roles for record in records),
        2,
    )
    available = list(records)
    writes = [
        row
        for row in c.log
        if row["method"] in ("POST", "PATCH", "DELETE")
        and ("/feedback" in row["path"] or multipart_feedback(row))
        and "feedback-configs" not in row["path"]
        and row["workspace"] == c.workspace
        and 200 <= row["status"] < 300
    ]
    for row in c.log:
        if (
            row["path"].endswith("/submit")
            and row["status"] == 200
            and row["workspace"] == c.workspace
        ):
            for feedback in row["response"]["feedback"]:
                writes.append(
                    {
                        **row,
                        "path": "/api/v1/feedback",
                        "synthetic": True,
                        "body_base64": base64.b64encode(
                            json.dumps({"id": feedback["id"]}).encode()
                        ).decode(),
                    }
                )
    for row in writes:
        body = base64.b64decode(row["body_base64"])
        if row["path"].startswith("/langsmith"):
            matches = [r for r in available if r.path == row["path"] and r.body == body]
        else:
            payload = json.loads(body) if body else {}
            identity = payload.get("id", row["path"].rsplit("/", 1)[-1])
            op = {"POST": "create", "PATCH": "update", "DELETE": "delete"}[row["method"]]
            matches = [
                r
                for r in available
                if r.protocol == "orrery-feedback"
                and r.path != COMPANION_PATH
                and json.loads(r.body)["op"] == op
                and json.loads(r.body)["feedback"]["id"] == identity
            ]
        # Multiple identical upserts are matched in receive/version order, one-to-one.
        matches.sort(key=lambda r: r.envelope.seq_base)
        c.check("accepted feedback write has archive record", True, bool(matches), 2)
        record = matches[0]
        available.remove(record)
        c.check("archive workspace", c.workspace, str(record.envelope.workspace_id), 2)
        entries = multipart_feedback(row)
        c.check(
            "feedback archive sequence count",
            multipart_operations(row) + len(entries) if row["path"] == MULTIPART_PATH else 1,
            record.envelope.seq_count,
            2,
        )
        c.check(
            "feedback archive precedes acknowledgment",
            True,
            record.envelope.received_us <= row["acked_us"],
            2,
        )
        if record.protocol != "orrery-feedback":
            # Rules 4: a LangSmith change is acknowledged with its resolved row beside it.
            c.check("LangSmith feedback is materialized", True, record.feedback_materialized, 2)
            refused = refused_positions(entries, configs or {})
            c.check(
                "archive names the refused feedback entries",
                sorted(refused),
                sorted(record.rejected_feedback),
                2,
            )
            block = range(
                record.envelope.seq_base, record.envelope.seq_base + record.envelope.seq_count
            )
            companions = [
                r
                for r in available
                if r.path == COMPANION_PATH
                and r.protocol == "orrery-feedback"
                and record_version(json.loads(r.body)) in block
            ]
            c.check(
                "materialized feedback has one companion per stored entry",
                max(len(entries), 1) - len(refused),
                len(companions),
                2,
            )
            for companion in companions:
                available.remove(companion)
                c.check(
                    "companion precedes acknowledgment",
                    True,
                    companion.envelope.received_us <= row["acked_us"],
                    2,
                )
            archived.append(ArchivedWrite(row, record, companions))
        else:
            archived.append(ArchivedWrite(row, record, [record]))
        if record.protocol == "orrery-feedback":
            normalized = json.loads(record.body)
            # The current wire wrapper carries version alongside feedback. Retain the
            # discrepancy with the prose's 'complete row including version' explicitly.
            c.check(
                "archive recorded write version",
                record.envelope.seq_base,
                record_version(normalized),
                2,
            )
    c.check(
        "no unexplained accepted feedback archive entries",
        0,
        sum("feedback" in r.protocol for r in available),
        2,
    )
    c.hit("feedback-archive-records-" + str(len(writes)))
    return archived


def metrics(c: Context) -> dict[str, float]:
    response = c.client.get("/metrics")
    c.check("metrics HTTP status", 200, response.status_code, 13)
    values: dict[str, float] = {}
    for line in response.text.splitlines():
        if line.startswith("#") or not line:
            continue
        match = re.fullmatch(r"([a-zA-Z_:][a-zA-Z0-9_:]*)(?:\{.*\})? ([0-9.eE+\-]+)", line)
        if match:
            values[match[1]] = values.get(match[1], 0) + float(match[2])
    return dict(values)


def metric_delta(
    c: Context, before: dict[str, float], after: dict[str, float], name: str, expected: int
) -> None:
    c.check("metric delta " + name, expected, after.get(name, 0) - before.get(name, 0), 13)
