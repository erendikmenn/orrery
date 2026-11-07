"""A model/probe failure remains distinguishable from a product mismatch."""

import json

from orrery_oracle_live.failures import write_exception


def test_harness_exception_has_repro_and_safe_static_report(tmp_path):
    write_exception(
        tmp_path,
        [{"action": "resend", "index": 0}],
        tmp_path / "ledger.jsonl",
        ValueError("synthetic request content must not be rendered"),
        seed=42,
        revision="fixture",
        endpoint="http://127.0.0.1:18484",
    )
    report = json.loads((tmp_path / "exception.json").read_text())
    assert "boundary not localized" in report["title"]
    assert "ValueError" in (tmp_path / "exception.html").read_text()
    assert "synthetic request content" not in (tmp_path / "exception.html").read_text()
    assert json.loads((tmp_path / "exception.plan.json").read_text()) == [
        {"action": "resend", "index": 0}
    ]
