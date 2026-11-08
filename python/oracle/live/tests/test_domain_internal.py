"""Internal observations must detect corruption independently of HTTP reads."""

import base64
import json
from types import SimpleNamespace
from uuid import UUID

import pytest
from orrery_oracle_live.domains.common import Context, Divergence
from orrery_oracle_live.domains.internal import feedback_archive, feedback_rows, metadata
from orrery_oracle_live.probes import Probes

from orrery_oracle.model.queue import JobModel


def test_sql_lease_key_presence_is_checked(tmp_path, monkeypatch):
    context = Context("http://oracle.invalid", 1)
    context.workspace = str(UUID(int=1))
    probes = Probes(tmp_path)
    model = JobModel()
    model.lease("worker")
    snapshot = {
        "jobs": [
            {
                "id": "job",
                "status": "leased",
                "attempts": 1,
                "max_attempts": 3,
                "key_present": False,
            }
        ]
    }
    monkeypatch.setattr(probes, "postgres", lambda *args: [{"snapshot": json.dumps(snapshot)}])
    machine = SimpleNamespace(name="queue", model=model, job={"id": "job"})
    try:
        with pytest.raises(Divergence, match="SQL job state"):
            metadata(context, probes, machine)
    finally:
        probes.close()
        context.close()


def test_accepted_feedback_requires_an_archive_record(tmp_path, monkeypatch):
    context = Context("http://oracle.invalid", 1)
    context.workspace = str(UUID(int=1))
    context.log.append(
        {
            "method": "POST",
            "path": "/langsmith/feedback",
            "role": None,
            "workspace": context.workspace,
            "status": 200,
            "body_base64": "e30=",
        }
    )
    probes = Probes(tmp_path)
    monkeypatch.setattr(probes, "archives", lambda workspace: [])
    try:
        with pytest.raises(Divergence, match="has archive record"):
            feedback_archive(context, probes)
    finally:
        probes.close()
        context.close()


def langsmith_feedback(context, *, materialized=True):
    body = b'{"id":"f"}'
    context.log.append(
        {
            "method": "POST",
            "path": "/langsmith/feedback",
            "workspace": context.workspace,
            "status": 202,
            "role": None,
            "body_base64": base64.b64encode(body).decode(),
            "acked_us": 2_000,
        }
    )
    envelope = SimpleNamespace(
        seq_base=7, seq_count=1, workspace_id=context.workspace, received_us=1_000
    )
    original = SimpleNamespace(
        path="/langsmith/feedback",
        protocol="langsmith-feedback",
        body=body,
        envelope=envelope,
        feedback_materialized=materialized,
        rejected_feedback=frozenset(),
    )
    companion = SimpleNamespace(
        path="/internal/feedback-materialization",
        protocol="orrery-feedback",
        body=b'{"op":"create","version":7,"feedback":{"id":"f"}}',
        envelope=envelope,
        feedback_materialized=False,
    )
    return original, companion


def archive_context():
    context = Context("http://oracle.invalid", 1)
    context.workspace = str(UUID(int=1))
    return context


def probes_with(records):
    return SimpleNamespace(archives=lambda workspace: records)


def test_a_langsmith_change_and_its_companion_explain_each_other():
    context = archive_context()
    original, companion = langsmith_feedback(context)
    feedback_archive(context, probes_with([original, companion]))


def native_feedback(context):
    body = b'{"id":"f"}'
    context.log.append(
        {
            "method": "POST",
            "path": "/api/v1/feedback",
            "workspace": context.workspace,
            "status": 201,
            "role": None,
            "body_base64": base64.b64encode(body).decode(),
            "acked_us": 2_000,
        }
    )


def test_a_companion_cannot_stand_in_for_a_native_write():
    context = archive_context()
    native_feedback(context)
    _, companion = langsmith_feedback(archive_context())
    with pytest.raises(Divergence, match="has archive record"):
        feedback_archive(context, probes_with([companion]))


def test_a_native_record_cannot_stand_in_for_a_companion():
    context = archive_context()
    original, companion = langsmith_feedback(context)
    native = SimpleNamespace(**{**vars(companion), "path": "/api/v1/feedback"})
    with pytest.raises(Divergence, match="one companion"):
        feedback_archive(context, probes_with([original, native]))


def test_a_companion_after_the_acknowledgment_is_a_divergence():
    context = archive_context()
    original, companion = langsmith_feedback(context)
    late = SimpleNamespace(**{**vars(original.envelope), "received_us": 3_000})
    companion.envelope = late
    with pytest.raises(Divergence, match="companion precedes acknowledgment"):
        feedback_archive(context, probes_with([original, companion]))


def test_a_langsmith_change_without_its_companion_is_a_divergence():
    context = archive_context()
    original, _ = langsmith_feedback(context)
    with pytest.raises(Divergence, match="one companion"):
        feedback_archive(context, probes_with([original]))


def test_a_langsmith_change_without_the_marker_is_a_divergence():
    context = archive_context()
    original, companion = langsmith_feedback(context, materialized=False)
    with pytest.raises(Divergence, match="materialized"):
        feedback_archive(context, probes_with([original, companion]))


def test_a_companion_nothing_explains_is_a_divergence():
    context = archive_context()
    original, companion = langsmith_feedback(context)
    body = b'{"op":"create","version":8,"feedback":{"id":"f"}}'
    stray = SimpleNamespace(**{**vars(companion), "body": body})
    with pytest.raises(Divergence, match="no unexplained"):
        feedback_archive(context, probes_with([original, companion, stray]))


def test_raw_feedback_selection_retains_deletions(tmp_path, monkeypatch):
    context = Context("http://oracle.invalid", 1)
    probes = Probes(tmp_path)
    old = {"id": "same", "version": 1, "is_deleted": 0}
    deleted = {"id": "same", "version": 2, "is_deleted": 1}
    monkeypatch.setattr(probes, "clickhouse", lambda *args, **kwargs: [deleted, old, deleted])
    try:
        assert feedback_rows(context, probes) == [deleted]
    finally:
        probes.close()
        context.close()


def batched_feedback(context, seq_count):
    """A multipart request with one run operation ahead of one feedback entry."""
    boundary = "b"
    parts = [
        ("post.r", b'{"id":"r"}'),
        ("post.r.inputs", b'{"q":1}'),
        ("feedback.f", b'{"id":"f","key":"k"}'),
    ]
    body = (
        b"".join(
            f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"\r\n\r\n'.encode()
            + value
            + b"\r\n"
            for name, value in parts
        )
        + f"--{boundary}--\r\n".encode()
    )
    context.log.append(
        {
            "method": "POST",
            "path": "/langsmith/runs/multipart",
            "content_type": "multipart/form-data; boundary=" + boundary,
            "workspace": context.workspace,
            "status": 202,
            "role": None,
            "body_base64": base64.b64encode(body).decode(),
            "acked_us": 2_000,
        }
    )
    envelope = SimpleNamespace(
        seq_base=7, seq_count=seq_count, workspace_id=context.workspace, received_us=1_000
    )
    original = SimpleNamespace(
        path="/langsmith/runs/multipart",
        protocol="langsmith-multipart",
        body=body,
        envelope=envelope,
        feedback_materialized=True,
        rejected_feedback=frozenset(),
    )
    companion = SimpleNamespace(
        path="/internal/feedback-materialization",
        protocol="orrery-feedback",
        body=b'{"op":"create","version":8,"feedback":{"id":"f"}}',
        envelope=envelope,
        feedback_materialized=False,
    )
    return original, companion


def test_a_batched_request_counts_its_run_operations_then_its_feedback():
    context = archive_context()
    original, companion = batched_feedback(context, seq_count=2)
    (write,) = feedback_archive(context, probes_with([original, companion]))
    assert write.resolved == [companion]


def test_a_batched_request_whose_block_leaves_out_its_run_operations_is_a_divergence():
    context = archive_context()
    original, companion = batched_feedback(context, seq_count=1)
    with pytest.raises(Divergence, match="sequence count"):
        feedback_archive(context, probes_with([original, companion]))
