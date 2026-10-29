from dataclasses import replace

import pytest

from orrery_oracle.ledger import (
    LedgerRecord,
    answer_record,
    attempts,
    decode,
    encode,
    field_hashes,
    operation_record,
    request_record,
)


def request(attempt=1, protocol="langsmith-run"):
    return request_record(
        "client-1",
        attempt,
        method="POST",
        path="/langsmith/runs",
        body=b"{}",
        sent_at_us=100,
        protocol=protocol,
        workspace="synthetic",
        scenario="LS-04",
        headers={
            "Authorization": "synthetic-canary",
            "X-Api-Key": "synthetic-key",
            "Cookie": "synthetic-cookie",
            "Content-Type": "application/json",
        },
    )


def test_record_per_operation_and_answer_and_round_trip():
    records = [
        request(),
        operation_record("client-1", 1, 0, kind="post", fields={"name": "a", "outputs": None}),
        answer_record("client-1", 1, status=202, acked_at_us=130, body={}),
    ]
    serialized = encode(records)
    assert "synthetic-canary" not in serialized
    assert "synthetic-key" not in serialized
    assert "synthetic-cookie" not in serialized
    assert decode(serialized) == records
    row = attempts(records)[0]
    assert row["acked"] is True
    assert row["latency_us"] == 30
    assert row["ops"][0]["fields"]["outputs"] is None
    assert row["ops"][0]["fields"]["name"].startswith("blake3:")
    assert field_hashes({"x": {"b": 1, "a": 2}}) == field_hashes({"x": {"a": 2, "b": 1}})


@pytest.mark.parametrize(
    ("status", "protocol", "acked"),
    [
        (202, "langsmith-batch", True),
        (409, "langsmith-run", True),
        (409, "langsmith-batch", False),
        (503, "langsmith-run", False),
        (None, "langsmith-run", False),
    ],
)
def test_acknowledgement_is_not_per_operation_acceptance(status, protocol, acked):
    records = [
        request(protocol=protocol),
        operation_record("client-1", 1, 0, kind="post", fields={}, expect="reject:invalid_field"),
        answer_record("client-1", 1, status=status, acked_at_us=101),
    ]
    row = attempts(records)[0]
    assert row["acked"] is acked
    assert row["ops"][0]["expect"] == "reject:invalid_field"


def test_retries_and_unacknowledged_tail_are_distinct():
    records = [
        request(),
        answer_record("client-1", 1, status=503, acked_at_us=150),
        request(attempt=2),
    ]
    rows = attempts(records)
    assert len(rows) == 2
    assert rows[1]["acked"] is False
    assert "status" not in rows[1]


def test_duplicate_or_unjoined_evidence_is_rejected():
    with pytest.raises(ValueError, match="duplicate request"):
        attempts([request(), request()])
    with pytest.raises(ValueError, match="no request"):
        attempts([answer_record("missing", 1, status=200, acked_at_us=101)])
    with pytest.raises(ValueError, match="precedes"):
        attempts([request(), answer_record("client-1", 1, status=200, acked_at_us=99)])
    op = operation_record("client-1", 1, 0, kind="post", fields={})
    with pytest.raises(ValueError, match="duplicate operation"):
        attempts([request(), op, op])


def test_corrupt_and_unsafe_ledger_records():
    original = request()
    with pytest.raises(ValueError, match="mismatch"):
        encode([replace(original, data={**original.data, "body_bytes": 999})])
    with pytest.raises(ValueError, match="unsafe ledger headers"):
        encode(
            [replace(original, data={**original.data, "headers": {"authorization": "synthetic"}})]
        )
    with pytest.raises(ValueError, match="BLAKE3"):
        encode([LedgerRecord("operation", "x", 1, {"index": 0, "fields": {"x": "raw text"}})])
    with pytest.raises(ValueError, match="version"):
        decode('{"v":2,"kind":"answer","req":"x","attempt":1,"data":{}}')
