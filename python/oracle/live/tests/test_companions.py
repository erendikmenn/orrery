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
    sent_columns,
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
        "thread_id": None,
        "source_type": "api",
        "source_user_id": None,
        "source_user_name": None,
        "source_metadata": None,
        "source_run_id": None,
        "comparative_experiment_id": None,
        "feedback_group_id": None,
        "feedback_config": None,
        "extra": None,
        "is_error": False,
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


def create_write(sent=None, base="/langsmith", **overrides):
    """A create of FEEDBACK through `base`, sending `sent` beside its content."""
    body = {"id": FEEDBACK, "run_id": RUN, "trace_id": RUN, "key": "quality", "score": 0.5}
    record = SimpleNamespace(envelope=envelope(10, 5))
    resolved = archived("create", 10, 5, score=0.5, **overrides)
    payload = json.dumps({**body, **(sent or {})}).encode()
    return ArchivedWrite(row("POST", base + "/feedback", payload), record, [resolved])


def clickhouse_time(text):
    return text.replace("T", " ").removesuffix("Z").split("+")[0]


def stored_row_of(record):
    """The `feedback_v2` row a companion describes, as the SQL probe returns it."""
    body = json.loads(record.body)
    row = dict(body["feedback"])
    for field in ("value", "correction", "extra", "feedback_config", "source_metadata"):
        if row[field] is not None:
            row[field] = json.dumps(row[field])
    row["is_error"] = int(row["is_error"])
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


SOURCE_RUN = str(UUID(int=12))
PAIRWISE = str(UUID(int=13))
CONFIG = {"type": "continuous", "min": 0, "max": 1}


@pytest.mark.parametrize(
    ("field", "garbage"),
    [
        ("extra", {"error": True}),
        ("is_error", True),
        ("feedback_config", {"type": "freeform"}),
        ("source_metadata", {"x": 1}),
        ("thread_id", "t"),
        ("source_user_id", "u"),
        ("source_user_name", "n"),
        ("source_run_id", SOURCE_RUN),
        ("comparative_experiment_id", PAIRWISE),
        ("feedback_group_id", PAIRWISE),
    ],
)
def test_a_column_that_was_not_sent_is_null_in_the_companion(field, garbage):
    write = create_write(**{field: garbage})
    with pytest.raises(Divergence, match="archived feedback row"):
        compare([write], merged_store([create_write()]))


@pytest.mark.parametrize(
    ("field", "garbage"),
    [("extra", {"note": "other"}), ("is_error", True), ("feedback_config", {"type": "freeform"})],
)
def test_a_stored_column_that_was_not_sent_is_null(field, garbage):
    write = create_write()
    (stored,) = merged_store([create_write(**{field: garbage})])
    with pytest.raises(Divergence, match="stored feedback row"):
        compare([write], [stored])


LANGSMITH_SENT = {
    "extra": {"note": "İ"},
    "error": True,
    "feedback_config": CONFIG,
    "feedback_source": {
        "type": "model",
        "metadata": {"__run": {"run_id": SOURCE_RUN}, "step": 1},
        "user_id": "u-1",
        "user_name": "Ünal",
    },
    "comparative_experiment_id": PAIRWISE,
    "feedback_group_id": PAIRWISE,
}
LANGSMITH_ROW = {
    "extra": {"note": "İ"},
    "is_error": True,
    "feedback_config": CONFIG,
    "source_type": "model",
    "source_metadata": {"__run": {"run_id": SOURCE_RUN}, "step": 1},
    "source_run_id": SOURCE_RUN,
    "source_user_id": "u-1",
    "source_user_name": "Ünal",
    "comparative_experiment_id": PAIRWISE,
    "feedback_group_id": PAIRWISE,
}


def test_a_langsmith_create_keeps_every_column_it_sent():
    write = create_write(LANGSMITH_SENT, **LANGSMITH_ROW)
    assert compare([write]).coverage == {"compared-row-create": 1, "compared-store-create": 1}


@pytest.mark.parametrize("field", sorted(LANGSMITH_ROW))
def test_a_langsmith_column_lost_on_the_way_is_a_divergence(field):
    write = create_write(LANGSMITH_SENT, **{**LANGSMITH_ROW, field: None})
    with pytest.raises(Divergence, match="archived feedback row"):
        compare([write], merged_store([create_write(LANGSMITH_SENT, **LANGSMITH_ROW)]))


@pytest.mark.parametrize(
    ("sent", "is_error"),
    [
        ({"error": True}, True),
        ({"extra": {"error": True}}, True),
        ({"error": False, "extra": {"error": False}}, False),
        ({"extra": {"error": "yes"}}, False),
    ],
)
def test_is_error_is_the_error_flag_or_extra_error(sent, is_error):
    assert sent_columns(sent, langsmith=True)["is_error"] is is_error


def test_a_native_create_keeps_its_source_type_and_extra():
    sent = {"source_type": "model", "extra": {"error": True}, "feedback_config": CONFIG}
    columns = {"source_type": "model", "extra": {"error": True}, "is_error": True}
    write = create_write(sent, "/api/v1", feedback_config=CONFIG, **columns)
    assert compare([write]).coverage == {"compared-row-create": 1, "compared-store-create": 1}
    lost = create_write(sent, "/api/v1", feedback_config=CONFIG, **{**columns, "is_error": False})
    with pytest.raises(Divergence, match="archived feedback row"):
        compare([lost], merged_store([write]))


def test_a_source_type_that_was_not_sent_is_not_compared():
    assert "source_type" not in sent_columns({}, langsmith=True)
    assert "source_type" not in sent_columns({"feedback_source": {}}, langsmith=True)
    assert "source_type" not in sent_columns({}, langsmith=False)
    write = create_write(source_type="app")
    assert compare([write]).coverage == {"compared-row-create": 1, "compared-store-create": 1}


@pytest.mark.parametrize(
    ("sent", "langsmith"),
    [
        ({"error": True}, False),
        ({"feedback_source": {"type": "api"}}, False),
        ({"source_run_id": SOURCE_RUN}, False),
        ({"thread_id": "t"}, True),
        ({"feedbackConfig": CONFIG}, True),
    ],
)
def test_a_column_this_model_does_not_read_is_refused(sent, langsmith):
    with pytest.raises(ValueError, match="outside declared feedback columns"):
        sent_columns(sent, langsmith=langsmith)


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


@pytest.mark.parametrize(
    ("field", "garbage"),
    [
        ("correction", json.dumps("other")),
        ("value", json.dumps({"a": 2})),
        ("comment", "other"),
        ("trace_id", str(UUID(int=77))),
        ("run_start_time", "2026-11-07 00:00:00.000002"),
        ("modified_at", "2026-11-07 00:00:00.000006"),
        ("is_deleted", 1),
    ],
)
def test_a_stored_row_that_differs_in_any_compared_column_is_a_divergence(field, garbage):
    write = create_write({"correction": {"fixed": 1}}, correction={"fixed": 1})
    (stored,) = merged_store([write])
    assert compare([write], [stored]).coverage["compared-store-create"] == 1
    with pytest.raises(Divergence, match="stored feedback row"):
        compare([write], [{**stored, field: garbage}])
