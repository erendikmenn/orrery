"""Offline replay of normalized, hand-written ledger evidence; no production client."""

import base64
from collections.abc import Iterable
from uuid import UUID

from ..ledger import LedgerRecord, attempts, field_hashes
from ..model.archive import parse_envelope
from ..model.canonical import Json, dumps
from ..model.events import Event, Identity, event_kind, make_event
from ..model.merge import merge_all
from .trace_report import LayerCheck, TraceReport, compare, merge_explanation


def _object(value: Json) -> dict[str, Json]:
    if not isinstance(value, dict):
        raise ValueError("offline replay needs a normalized model object")
    return value


def _text(value: Json) -> str:
    if not isinstance(value, str):
        raise ValueError("offline replay needs a text field")
    return value


def _integer(value: Json) -> int:
    if not isinstance(value, int) or isinstance(value, bool):
        raise ValueError("offline replay needs integer microseconds or index")
    return value


def replay(records: Iterable[LedgerRecord], *, command: str, oplog: str) -> tuple[TraceReport, str]:
    """Compare independently merged normalized snapshots with supplied L5 evidence.

    This deliberately does not claim to decode protocol wire operations or probe
    a live database. The L0 wire digest and the synthetic normalized model view
    are both retained; their protocol-normalization boundary is unchecked.
    """
    ledger = list(records)
    groups = attempts(ledger)
    if not groups:
        raise ValueError("empty replay ledger")
    checks: list[LayerCheck] = []
    inputs: list[Json] = []
    events: list[Event] = []
    previous_by_process: dict[str, int] = {}
    for step, request in enumerate(groups, 1):
        req, attempt = _text(request["req"]), _integer(request["attempt"])
        related = [record for record in ledger if (record.req, record.attempt) == (req, attempt)]
        inputs.append(
            {
                "step": step,
                "method": request["method"],
                "path": request["path"],
                "process": request["process"],
                "body_sha256": request["body_sha256"],
                "body_bytes": request["body_bytes"],
                "model_view": request["ops"],
            }
        )
        checks.append(
            LayerCheck(0, "pass", note=f"{req}/{attempt}: ledger wire length and SHA-256 verified")
        )
        if "expected_status" in request:
            checks.append(
                compare(
                    1, request["expected_status"], request.get("status"), note=f"{req}/{attempt}"
                )
            )
        archived = [
            row for row in related if row.kind == "observation" and row.data.get("layer") == "L2"
        ]
        if not archived:
            checks.append(
                LayerCheck(2, "unchecked", note=f"{req}/{attempt}: no archive envelope supplied")
            )
            continue
        if len(archived) != 1:
            raise ValueError("expected exactly one archived request observation")
        observation = archived[0].data
        envelope_data = _object(observation.get("envelope"))
        body = base64.b64decode(_text(observation.get("body_b64")), validate=True)
        archive = parse_envelope(envelope_data, body)
        process = _text(request["process"])
        try:
            archive.envelope.validate_observation(
                _integer(request["sent_at_us"]),
                _integer(request["acked_at_us"]),
                previous_seq_end=previous_by_process.get(process),
            )
        except ValueError as exc:
            checks.append(
                LayerCheck(2, "fail", "server choices within observed interval", str(exc))
            )
            continue
        previous_by_process[process] = archive.envelope.seq_base + archive.envelope.seq_count - 1
        sent_body = base64.b64decode(_text(request["body_b64"]), validate=True)
        expected_archive: dict[str, Json] = {
            "workspace": request["workspace"],
            "protocol": request["protocol"],
            "path": request["path"],
            "body_b64": base64.b64encode(sent_body).decode(),
        }
        observed_archive: dict[str, Json] = {
            "workspace": str(archive.envelope.workspace_id),
            "protocol": archive.protocol,
            "path": archive.path,
            "body_b64": base64.b64encode(archive.body).decode(),
        }
        archive_check = compare(
            2,
            expected_archive,
            observed_archive,
            note="Envelope/body evidence only; physical archive framing not observed",
        )
        checks.append(archive_check)
        if archive_check.status == "fail":
            continue
        for operation in related:
            if operation.kind != "operation" or operation.data["expect"] != "accept":
                continue
            model = _object(operation.data.get("model"))
            identity_data = _object(model.get("identity"))
            values = _object(model.get("values"))
            if field_hashes(values) != operation.data["fields"]:
                raise ValueError("operation hashes disagree with normalized model values")
            resolved = Identity(
                UUID(_text(identity_data["workspace_id"])),
                UUID(_text(identity_data["project_id"])),
                UUID(_text(identity_data["trace_id"])),
                UUID(_text(identity_data["run_id"])),
                _integer(identity_data["start_us"]),
            )
            source = _text(model.get("source", "langsmith"))
            if source not in ("langsmith", "otlp"):
                raise ValueError("offline demo supports LangSmith and OTLP snapshots")
            kind = event_kind(
                "langsmith" if source == "langsmith" else "otlp",
                create=operation.data["kind"] == "post",
                has_end=values.get("end_time") is not None,
            )
            events.append(
                make_event(
                    resolved,
                    archive.envelope,
                    _integer(operation.data["index"]),
                    kind,
                    "langsmith" if source == "langsmith" else "otlp",
                    values,
                )
            )
    merged = merge_all(events)
    explanations: list[tuple[str, str, bool]] = []
    for identity, result in merged.items():
        for event in events:
            if event.identity != identity:
                continue
            for name, value in event.values.items():
                if value is None or name.endswith("_set"):
                    continue
                key = (
                    f"event={event.event_id} precedence={event.key[0]} time_us={event.event_us} "
                    f"phase={event.key[2]} seq={event.seq} value={dumps(value)}"
                )
                explanations.append(
                    (f"{identity.run_id}/{name}", key, result.winners.get(name) == event.event_id)
                )
    for record in ledger:
        if record.kind != "observation" or record.data.get("layer") != "L5":
            continue
        run_id = UUID(_text(record.data.get("run_id")))
        workspace_id = UUID(_text(record.data.get("workspace_id")))
        matches = [
            run
            for identity, run in merged.items()
            if identity.run_id == run_id and identity.workspace_id == workspace_id
        ]
        if len(matches) != 1:
            checks.append(LayerCheck(5, "unchecked", note="No unique independently predicted run"))
            continue
        result = matches[0]
        selected = record.data.get("fields")
        expected = (
            result.values
            if selected is None
            else {_text(name): result.values.get(_text(name)) for name in selected}
            if isinstance(selected, list)
            else None
        )
        if expected is None:
            raise ValueError("observation fields must be a list")
        checks.append(compare(5, expected, record.data.get("values"), note=str(run_id)))
    first = groups[0]
    report = TraceReport(
        _text(first["scenario"]),
        "Normalized ledger → merge → observed state",
        inputs,
        tuple(checks),
        command,
        oplog,
        _text(first["workspace"]),
        policies={
            "canonical_keys": "sorted",
            "canonical_numbers": "preserve",
            "has_start": "langsmith",
            "event_count": "rows",
            "scope": "offline normalized snapshots; protocol decoding unverified",
        },
    )
    return report, merge_explanation(explanations)
