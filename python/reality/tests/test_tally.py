"""A case counts once per layer, with the worst thing that happened to it there."""

from typing import Any

from orrery_reality import tally


def case(channel: str = "langsmith") -> dict[str, Any]:
    return {
        "case": {"kind": "real", "channel": channel},
        "closed_roots": 1,
        "oracle": {"layers": {"L3": {"pass": 4, "fail": 1}, "L5": {"pass": 2, "spec_gap": 1}}},
        "layers": {
            "L11": {
                "jobs": {"created": 1, "roots_on_the_wire": 1, "by_status": {"succeeded": 1}},
                "oracle": {},
            },
            "L12": {"jobs": {"feedback_rows": 1}},
            "L14": {"replay": {"same_reads": False}},
            "L15": {"logs": {"warnings_and_errors": 0, "payload_text_in_logs": 0}},
        },
    }


def test_the_worst_status_of_a_layer_stands_for_the_case() -> None:
    table = tally.layer_table([case()])
    assert table["L3"]["langsmith"] == {"fail": 1}
    assert table["L5"]["langsmith"] == {"spec_gap": 1}
    assert table["L0"]["langsmith"] == {"did not run": 1}


def test_probed_layers_come_from_the_campaigns_own_checks() -> None:
    table = tally.layer_table([case()])
    assert table["L11"]["langsmith"] == {"pass": 1}
    assert table["L12"]["langsmith"] == {"pass": 1}
    assert table["L14"]["langsmith"] == {"fail": 1}
    assert table["L15"]["langsmith"] == {"pass": 1}


def test_a_probe_that_never_ran_says_so() -> None:
    item = case()
    del item["layers"]["L14"]
    item["layers"]["L11"].pop("jobs")
    assert tally.probe_status("L14", item) == "did not run"
    assert tally.probe_status("L11", item) == "did not run"


def test_a_job_left_unfinished_fails_its_layer() -> None:
    item = case()
    item["layers"]["L11"]["jobs"]["by_status"] = {"succeeded": 1, "dead": 1}
    assert tally.probe_status("L11", item) == "fail"
