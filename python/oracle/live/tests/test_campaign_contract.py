"""Audit evidence must not be overwritten by another campaign."""

import pytest
from orrery_oracle_live.checker import signature
from orrery_oracle_live.machine import Campaign

from orrery_oracle.report.trace_report import compare


def test_existing_output_refused_before_any_connection(tmp_path):
    (tmp_path / "ledger.jsonl").write_text("existing evidence")
    with pytest.raises(FileExistsError, match="fresh --output"):
        Campaign(tmp_path)
    assert (tmp_path / "ledger.jsonl").read_text() == "existing evidence"


def test_failure_signature_keeps_boundary_and_field_not_row_position():
    first = compare(3, [{"seq": 1}], [{"seq": 2}], note="C3")
    later = compare(3, [{}, {"seq": 1}], [{}, {"seq": 2}], note="C3")
    assert signature(first) == signature(later) == "L3:C3:/seq"
    assert signature(compare(5, first.expected, first.observed, note="V1")) != signature(first)


def test_shared_default_ports_are_refused_before_connecting(tmp_path):
    with pytest.raises(ValueError, match="this lane"):
        Campaign(tmp_path, endpoint="http://127.0.0.1:8484")
