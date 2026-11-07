"""The rows a feedback archive record must hold, folded from the oracle's own writes.

`orrery-feedback` is the complete row written, and a companion is that record for a
LangSmith change (data-model 8.4 and 10). So its content is predicted from what was
sent, not read back: the rows in the store are a second, separate comparison.
"""

import base64
import json
from dataclasses import dataclass
from email import policy
from email.parser import BytesParser
from typing import Any

from orrery_oracle.model.events import timestamp_us
from orrery_oracle.model.feedback import FeedbackModel, fits

from ..probes import Probes
from .common import Context

MULTIPART_PATH = "/langsmith/runs/multipart"
CONTENT = ("key", "score", "value", "comment", "correction")
OPERATIONS = {"POST": "create", "PATCH": "update", "DELETE": "delete"}


@dataclass(frozen=True)
class ArchivedWrite:
    """One accepted change, its archived request and the records holding its rows."""

    row: dict[str, Any]
    record: Any
    resolved: list[Any]


def record_version(body: dict[str, Any]) -> Any:
    """The row's version: data-model 8.4 puts it in the row, the wire carries it beside it."""
    return body.get("version", body.get("feedback", {}).get("version"))


def body_of(row: dict[str, Any]) -> bytes:
    return base64.b64decode(row["body_base64"])


def _part_names(row: dict[str, Any]) -> list[tuple[str, Any]]:
    if row["path"] != MULTIPART_PATH:
        return []
    header = ("Content-Type: " + row["content_type"] + "\r\n\r\n").encode()
    message = BytesParser(policy=policy.default).parsebytes(header + body_of(row))
    return [
        (str(part.get_param("name", header="content-disposition")), part)
        for part in message.iter_parts()
    ]


def multipart_feedback(row: dict[str, Any]) -> list[dict[str, Any]]:
    """The `feedback.{id}` parts of a multipart request, in wire order."""
    entries: list[dict[str, Any]] = []
    for name, part in _part_names(row):
        if name.startswith("feedback."):
            payload = part.get_payload(decode=True)
            if not isinstance(payload, bytes):
                raise ValueError("feedback part has no bytes")
            entries.append(json.loads(payload))
    return entries


def multipart_operations(row: dict[str, Any]) -> int:
    """The run operations of a multipart request: its `post.{id}` and `patch.{id}` parts.

    Data-model 8.4: a LangSmith request's seq block counts these first, then its
    feedback entries, so they come ahead of every entry's version.
    """
    return sum(
        1
        for name, _ in _part_names(row)
        if len(pieces := name.split(".")) == 2 and pieces[0] in ("post", "patch")
    )


def refused_positions(entries: list[dict[str, Any]], configs: dict[str, Any]) -> set[int]:
    """Data-model 8.4: entries refused for what the body alone does not tell."""
    return {
        position
        for position, entry in enumerate(entries)
        if entry["key"] in configs
        and not fits(configs[entry["key"]], entry.get("score"), entry.get("value"))
    }


def apply(
    model: FeedbackModel, write: ArchivedWrite, configs: dict[str, Any]
) -> list[tuple[str, int, str]]:
    """Fold one write into the model: (operation, version, id) for each row it wrote."""
    row, record = write.row, write.record
    received, base = str(record.envelope.received_us), record.envelope.seq_base
    entries = multipart_feedback(row)
    if entries:
        refused = refused_positions(entries, configs)
        first = base + multipart_operations(row)
        return [
            ("create", first + position, _create(model, entry, received))
            for position, entry in enumerate(entries)
            if position not in refused
        ]
    operation = OPERATIONS[row["method"]]
    body = body_of(row)
    identity = str(row["path"]).rsplit("/", 1)[-1]
    if operation == "create":
        return [("create", base, _create(model, json.loads(body), received))]
    if operation == "update":
        model.update(identity, json.loads(body))
    else:
        model.delete(identity)
    return [(operation, base, identity)]


def _create(model: FeedbackModel, entry: dict[str, Any], received: str) -> str:
    model.create({**entry, "target": "run"}, created_at=received)
    return str(entry["id"])


def expected_row(
    model: FeedbackModel, identity: str, received_us: int, filing: dict[str, Any]
) -> dict[str, Any]:
    row = model.rows[identity]
    return {
        "id": identity,
        "target": "run",
        "run_id": row["run_id"],
        "trace_id": row["trace_id"],
        "project_id": filing["project_id"],
        "run_start_time": timestamp_us(filing["run_start_time"]),
        **{field: row.get(field) for field in CONTENT},
        "created_at": int(str(row["created_at"])),
        "modified_at": received_us,
    }


def archived_row(body: dict[str, Any], expected: dict[str, Any]) -> dict[str, Any]:
    row = body["feedback"]
    actual = {key: row.get(key) for key in expected}
    for field in ("created_at", "modified_at", "run_start_time"):
        if isinstance(actual[field], str):
            actual[field] = timestamp_us(actual[field])
    return actual


def stored_row(row: dict[str, Any], expected: dict[str, Any]) -> dict[str, Any]:
    actual = {key: row.get(key) for key in expected if key != "target"}
    if row["score_is_bool"] and row["score"] is not None:
        actual["score"] = bool(row["score"])
    for field in ("value", "correction"):
        if actual[field] is not None:
            actual[field] = json.loads(str(actual[field]))
    for field in ("created_at", "modified_at", "run_start_time"):
        actual[field] = timestamp_us(str(actual[field]).replace(" ", "T") + "Z")
    return actual


def compare_rows(
    c: Context,
    probes: Probes,
    writes: list[ArchivedWrite],
    filing: dict[str, Any],
    configs: dict[str, Any] | None = None,
) -> None:
    """Every row a write resolved, against the model and then against the store.

    `feedback_v2` keeps only the newest version of an id once it merges, so an older
    row may be gone. The newest must not be: each id's newest stored row has to be at
    the version of its last write, and no stored row may be at a version no write had.
    """
    model = FeedbackModel()
    stored = {
        (str(row["id"]), int(str(row["version"]))): row
        for row in probes.clickhouse("domain_feedback", workspace=c.workspace)
    }
    written: dict[str, int] = {}
    versions: set[tuple[str, int]] = set()
    passed_over: set[str] = set()
    for write in writes:
        if write.row.get("synthetic"):
            passed_over.add(str(json.loads(body_of(write.row)).get("id")))
            continue
        resolved = {
            (json.loads(record.body)["feedback"]["id"]): json.loads(record.body)
            for record in write.resolved
        }
        for operation, version, identity in apply(model, write, configs or {}):
            written[identity] = max(version, written.get(identity, version))
            versions.add((identity, version))
            body = resolved.get(identity, {"feedback": {}})
            expected = expected_row(model, identity, write.record.envelope.received_us, filing)
            if (
                write.row.get("path", "").startswith("/langsmith")
                and operation == "update"
                and body.get("op") == "create"
            ):
                # G6 in FINDINGS.md: a companion of a PATCH says `create`. Only that value
                # is known; any other is checked like every operation.
                c.known_check("G6", "companion of an update", operation, body.get("op"), 2)
            else:
                c.check("archived feedback operation", operation, body.get("op"), 2)
            c.check("archived feedback version", version, record_version(body), 2)
            c.check("archived feedback row", expected, archived_row(body, expected), 2)
            in_store = stored.get((identity, version))
            if in_store is not None:
                without_target = {k: v for k, v in expected.items() if k != "target"}
                c.check(
                    "stored feedback row",
                    {**without_target, "is_deleted": int(operation == "delete")},
                    {
                        **stored_row(in_store, expected),
                        "is_deleted": in_store["is_deleted"],
                    },
                    3,
                )
                c.hit("compared-store-" + operation)
            c.hit("compared-row-" + operation)
    held = [pair for pair in stored if pair[0] not in passed_over]
    newest: dict[str, int] = {}
    for identity, version in held:
        newest[identity] = max(version, newest.get(identity, version))
    c.check("newest stored feedback version is the last write's", written, newest, 3)
    c.check(
        "stored feedback rows at a version no write had",
        [],
        sorted(
            f"{identity}@{version}"
            for identity, version in held
            if (identity, version) not in versions
        ),
        3,
    )
