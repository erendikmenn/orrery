"""What a companion must hold, against records built by hand from data-model 8.4 and 10."""

import base64
import json
from types import SimpleNamespace
from uuid import UUID

import pytest
from orrery_oracle_live.domains import companions
from orrery_oracle_live.domains.common import Context, Divergence
from orrery_oracle_live.domains.companions import (
    ArchivedWrite,
    compare_rows,
    multipart_feedback,
    multipart_operations,
    refused_positions,
)

FEEDBACK = str(UUID(int=7))
RUN = str(UUID(int=8))
PROJECT = str(UUID(int=9))
START = "2026-11-07T00:00:00.000001+00:00"
CONFIGS = {"quality": {"type": "continuous", "min": 0, "max": 1}}
FILING = {"project_id": PROJECT, "run_id": RUN, "run_start_time": START}


def row(method, path, body, content_type="application/json"):
    return {
        "method": method,
        "path": path,
        "body_base64": base64.b64encode(body).decode(),
        "content_type": content_type,
    }


def archived(op, version, received, **content):
    created = content.pop("created", received)
    feedback = {
        "id": FEEDBACK,
        "target": "run",
        "run_id": RUN,
        "trace_id": RUN,
        "project_id": PROJECT,
        "run_start_time": START,
        "key": "quality",
        "score": None,
        "value": None,
        "comment": None,
        "correction": None,
        "created_at": iso(created),
        "modified_at": iso(received),
        **content,
    }
    body = json.dumps({"op": op, "version": version, "feedback": feedback}).encode()
    return SimpleNamespace(body=body)


def iso(received):
    return f"2026-11-07T00:00:00.{received:06d}Z"


def envelope(seq_base, received):
    # Epoch microseconds of `iso(received)`.
    return SimpleNamespace(seq_base=seq_base, received_us=1_794_009_600_000_000 + received)


def create_write(**overrides):
    body = {"id": FEEDBACK, "run_id": RUN, "trace_id": RUN, "key": "quality", "score": 0.5}
    record = SimpleNamespace(envelope=envelope(10, 5))
    resolved = archived("create", 10, 5, score=0.5, **overrides)
    return ArchivedWrite(
        row("POST", "/langsmith/feedback", json.dumps(body).encode()), record, [resolved]
    )


def clickhouse_time(text):
    return text.replace("T", " ").removesuffix("Z").split("+")[0]


def stored_row_of(record):
    """The `feedback_v2` row a companion describes, as the SQL probe returns it."""
    body = json.loads(record.body)
    row = dict(body["feedback"])
    for field in ("value", "correction"):
        if row[field] is not None:
            row[field] = json.dumps(row[field])
    for field in ("created_at", "modified_at", "run_start_time"):
        row[field] = clickhouse_time(row[field])
    return {
        **row,
        "version": body["version"],
        "is_deleted": int(body["op"] == "delete"),
        "score_is_bool": int(isinstance(row["score"], bool)),
    }


def merged_store(writes):
    """A merged store: the newest row of each id the companions describe."""
    newest = {}
    for write in writes:
        for record in write.resolved:
            row = stored_row_of(record)
            if row["id"] not in newest or row["version"] > newest[row["id"]]["version"]:
                newest[row["id"]] = row
    return list(newest.values())


def compare(writes, stored=None):
    context = Context("http://oracle.invalid", 1)
    context.workspace = str(UUID(int=1))
    rows = merged_store(writes) if stored is None else stored
    probes = SimpleNamespace(clickhouse=lambda *args, **kwargs: list(rows))
    try:
        compare_rows(context, probes, writes, FILING, CONFIGS)
    finally:
        context.close()
    return context


def test_a_companion_holding_what_was_sent_passes():
    assert compare([create_write()]).coverage == {
        "compared-row-create": 1,
        "compared-store-create": 1,
    }


def test_a_store_whose_older_versions_merged_away_passes():
    first = create_write()
    patch = row("PATCH", "/langsmith/feedback/" + FEEDBACK, b'{"comment":"later"}')
    update = ArchivedWrite(
        patch,
        SimpleNamespace(envelope=envelope(20, 9)),
        [archived("update", 20, 9, created=5, score=0.5, comment="later")],
    )
    coverage = compare([first, update]).coverage
    assert (coverage["compared-row-create"], coverage["compared-store-update"]) == (1, 1)
    assert "compared-store-create" not in coverage


def test_a_store_without_the_newest_version_is_a_divergence():
    first = create_write()
    patch = row("PATCH", "/langsmith/feedback/" + FEEDBACK, b'{"comment":"later"}')
    update = ArchivedWrite(
        patch,
        SimpleNamespace(envelope=envelope(20, 9)),
        [archived("update", 20, 9, created=5, score=0.5, comment="later")],
    )
    with pytest.raises(Divergence, match="newest stored feedback version"):
        compare([first, update], merged_store([first]))


def test_a_store_with_its_newest_row_at_another_version_is_a_divergence():
    first = create_write()
    (stored,) = merged_store([first])
    with pytest.raises(Divergence, match="newest stored feedback version"):
        compare([first], [{**stored, "version": 11, "score": 0.25, "comment": "garbage"}])


def test_a_store_with_a_row_at_a_version_no_write_had_is_a_divergence():
    first = create_write()
    (stored,) = merged_store([first])
    with pytest.raises(Divergence, match="a version no write had"):
        compare([first], [stored, {**stored, "version": 9}])


def test_a_stored_id_no_write_made_is_a_divergence():
    first = create_write()
    (stored,) = merged_store([first])
    with pytest.raises(Divergence, match="newest stored feedback version"):
        compare([first], [stored, {**stored, "id": str(UUID(int=55))}])


@pytest.mark.parametrize(
    ("overrides", "label"),
    [
        ({"comment": "not sent"}, "archived feedback row"),
        ({"score": 0.75}, "archived feedback row"),
        ({"project_id": str(UUID(int=10))}, "archived feedback row"),
        ({"created": 6}, "archived feedback row"),
    ],
)
def test_a_companion_with_other_content_is_a_divergence(overrides, label):
    write = create_write()
    body = json.loads(write.resolved[0].body)
    for key, value in overrides.items():
        if key == "created":
            body["feedback"]["created_at"] = iso(value)
        else:
            body["feedback"][key] = value
    write.resolved[0].body = json.dumps(body).encode()
    with pytest.raises(Divergence, match=label):
        compare([write])


def test_a_companion_of_another_version_is_a_divergence():
    write = create_write()
    write.resolved[0].body = archived("create", 11, 5, score=0.5).body
    with pytest.raises(Divergence, match="archived feedback version"):
        compare([write])


def test_a_write_without_its_row_is_a_divergence():
    write = create_write()
    missing = ArchivedWrite(write.row, write.record, [])
    with pytest.raises(Divergence, match="archived feedback operation"):
        compare([missing])


def test_an_update_keeps_filing_and_first_write_time_and_changes_only_the_patch():
    first = create_write()
    patch = row("PATCH", "/langsmith/feedback/" + FEEDBACK, b'{"comment":"later"}')
    update = ArchivedWrite(
        patch,
        SimpleNamespace(envelope=envelope(20, 9)),
        [archived("update", 20, 9, created=5, score=0.5, comment="later")],
    )
    assert compare([first, update]).coverage["compared-row-update"] == 1


def langsmith_patch(op):
    patch = row("PATCH", "/langsmith/feedback/" + FEEDBACK, b'{"comment":"later"}')
    return ArchivedWrite(
        patch,
        SimpleNamespace(envelope=envelope(20, 9)),
        [archived(op, 20, 9, created=5, score=0.5, comment="later")],
    )


def test_a_langsmith_patch_companion_that_says_create_is_the_known_g6():
    context = compare([create_write(), langsmith_patch("create")])
    assert context.known == {"G6"}
    assert context.coverage["compared-row-update"] == 1


@pytest.mark.parametrize("op", ["delete", None, "garbage"])
def test_a_langsmith_patch_companion_with_another_operation_is_a_divergence(op):
    with pytest.raises(Divergence, match="archived feedback operation"):
        compare([create_write(), langsmith_patch(op)])


def test_a_delete_is_a_tombstone_of_the_last_content():
    first = create_write()
    delete = ArchivedWrite(
        row("DELETE", "/langsmith/feedback/" + FEEDBACK, b""),
        SimpleNamespace(envelope=envelope(30, 11)),
        [archived("delete", 30, 11, created=5, score=0.5)],
    )
    tombstone = {
        **json.loads(delete.resolved[0].body)["feedback"],
        "version": 30,
        "is_deleted": 1,
        "score_is_bool": 0,
    }
    tombstone["created_at"] = "2026-11-07 00:00:00.000005"
    tombstone["modified_at"] = "2026-11-07 00:00:00.000011"
    tombstone["run_start_time"] = "2026-11-07 00:00:00.000001"
    assert compare([first, delete], [tombstone]).coverage["compared-row-delete"] == 1


def test_a_store_that_disagrees_with_the_archive_is_a_divergence():
    first = create_write()
    stored = {
        **json.loads(first.resolved[0].body)["feedback"],
        "version": 10,
        "is_deleted": 0,
        "score_is_bool": 0,
        "score": 0.25,
        "created_at": "2026-11-07 00:00:00.000005",
        "modified_at": "2026-11-07 00:00:00.000005",
        "run_start_time": "2026-11-07 00:00:00.000001",
    }
    with pytest.raises(Divergence, match="stored feedback row"):
        compare([first], [stored])


def multipart(*entries, runs=()):
    """`runs` are (part name, JSON) pairs sent ahead of the `feedback.{id}` parts."""
    boundary = "b"
    named = [*runs, *(("feedback." + entry["id"], entry) for entry in entries)]
    parts = b"".join(
        (
            f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"'
            "\r\nContent-Type: application/json\r\n\r\n"
        ).encode()
        + json.dumps(value).encode()
        + b"\r\n"
        for name, value in named
    )
    return row(
        "POST",
        companions.MULTIPART_PATH,
        parts + f"--{boundary}--\r\n".encode(),
        "multipart/form-data; boundary=" + boundary,
    )


def test_batched_entries_are_read_in_wire_order():
    first, second = {"id": "a", "key": "k"}, {"id": "b", "key": "k"}
    assert multipart_feedback(multipart(first, second)) == [first, second]
    assert multipart_feedback(row("POST", "/langsmith/feedback", b"{}")) == []


def test_a_refused_entry_keeps_its_position():
    entries = [{"key": "quality", "score": 2}, {"key": "quality", "score": 1}, {"key": "free"}]
    assert refused_positions(entries, CONFIGS) == {0}


def test_a_stored_entry_after_a_refused_one_keeps_the_version_of_its_position():
    good = {"id": FEEDBACK, "run_id": RUN, "trace_id": RUN, "key": "quality", "score": 0.5}
    bad = {**good, "id": str(UUID(int=99)), "score": 2}
    write = ArchivedWrite(
        multipart(bad, good),
        SimpleNamespace(envelope=envelope(40, 5)),
        [archived("create", 41, 5, score=0.5)],
    )
    assert compare([write]).coverage == {"compared-row-create": 1, "compared-store-create": 1}
    write.resolved[0].body = archived("create", 40, 5, score=0.5).body
    with pytest.raises(Divergence, match="archived feedback version"):
        compare([write])


RUN_PARTS = (
    ("post." + RUN, {"id": RUN, "trace_id": RUN, "name": "r"}),
    ("post." + RUN + ".inputs", {"q": 1}),
    ("patch." + RUN, {"id": RUN, "trace_id": RUN}),
)


def test_run_operations_are_the_main_parts_only():
    assert multipart_operations(multipart(runs=RUN_PARTS)) == 2
    assert multipart_operations(multipart({"id": "a", "key": "k"})) == 0
    assert multipart_operations(row("POST", "/langsmith/feedback", b"{}")) == 0


def test_the_versions_of_batched_entries_follow_the_run_operations_of_their_request():
    good = {"id": FEEDBACK, "run_id": RUN, "trace_id": RUN, "key": "quality", "score": 0.5}
    bad = {**good, "id": str(UUID(int=99)), "score": 2}
    write = ArchivedWrite(
        multipart(bad, good, runs=RUN_PARTS),
        SimpleNamespace(envelope=envelope(40, 5)),
        [archived("create", 43, 5, score=0.5)],
    )
    assert compare([write]).coverage == {"compared-row-create": 1, "compared-store-create": 1}
    write.resolved[0].body = archived("create", 41, 5, score=0.5).body
    with pytest.raises(Divergence, match="archived feedback version"):
        compare([write])


def test_a_write_the_oracle_cannot_fold_is_passed_over():
    write = create_write()
    synthetic = ArchivedWrite({**write.row, "synthetic": True}, write.record, [])
    assert compare([synthetic], merged_store([write])).coverage == {}
