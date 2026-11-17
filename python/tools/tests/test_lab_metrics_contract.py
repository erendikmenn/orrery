"""The lab must observe the actual OpenMetrics namespace and byte-unit gauge."""

from __future__ import annotations

import importlib
import io
import sys
from pathlib import Path
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "lab"))
observers = importlib.import_module("orrery_lab.observers")

# Names, units and family declarations emitted by orrery-core's real registry.
# Healthy lazy counter families may be absent until their first labelled event.
HEALTHY = """# TYPE orrery_http_requests counter
orrery_http_requests_total{method="GET",route="/readyz",status="200"} 9
# TYPE orrery_ingest_requests counter
orrery_ingest_requests_total{protocol="otlp-http-json",result="ok"} 4
# TYPE orrery_memory_budget_reserved_bytes gauge
orrery_memory_budget_reserved_bytes{budget="ingest"} 0
orrery_memory_budget_reserved_bytes{budget="read"} 0
# TYPE orrery_writer_insert_retries counter
orrery_writer_insert_retries_total 0
# EOF
"""

FAILED = HEALTHY.replace(
    "# EOF",
    """# TYPE orrery_ingest_rejected_operations counter
orrery_ingest_rejected_operations_total{reason="schema"} 5
# TYPE orrery_memory_budget_rejections counter
orrery_memory_budget_rejections_total{budget="ingest"} 6
orrery_http_requests_total{method="GET",route="/api/v1/runs/{run_id}",status="500"} 2
orrery_http_requests_total{method="POST",route="/runs",status="503"} 1
orrery_ingest_requests_total{protocol="otlp-http-json",result="decode"} 3
# EOF""",
).replace("orrery_writer_insert_retries_total 0", "orrery_writer_insert_retries_total 7")


def drift_with(monkeypatch: pytest.MonkeyPatch, *pages: str) -> Any:
    pending = list(pages)

    def read(*args: Any, **kwargs: Any) -> io.BytesIO:
        return io.BytesIO(pending.pop(0).encode())

    monkeypatch.setattr(observers.urllib.request, "urlopen", read)
    return observers.Drift("http://unused", None)


def test_counter_oracle_reads_every_exported_alarm_family() -> None:
    samples = observers.parse_metrics(FAILED)
    assert observers.counters(samples) == {
        "http_5xx": 3,
        "ingest_failed": 3,
        "ingest_rejected": 5,
        "memory_budget_rejections": 6,
        "writer_insert_retries": 7,
    }
    assert len(observers.server_errors(samples)) == 2


def test_byte_gauges_are_observed_instead_of_defaulting_to_zero(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    page = HEALTHY.replace('budget="ingest"} 0', 'budget="ingest"} 17').replace(
        'budget="read"} 0', 'budget="read"} 19'
    )
    drift = drift_with(monkeypatch, page)
    assert drift.sample() == []
    assert drift.samples[-1]["budget_reserved"] == 36


@pytest.mark.parametrize("page", ["", "# EOF\n", HEALTHY.replace("orrery_", "")])
def test_absent_or_legacy_metrics_cannot_be_a_healthy_sample(
    page: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    with pytest.raises(ValueError, match="metrics"):
        drift_with(monkeypatch, page).sample()


def test_healthy_lazy_rejection_families_need_no_zero_series(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    drift = drift_with(monkeypatch, HEALTHY)
    assert drift.sample() == []
    assert drift.samples[-1]["budget_reserved"] == 0
    assert all(value == 0 for value in drift.samples[-1]["counters"].values())


@pytest.mark.parametrize(
    "family", ["orrery_ingest_rejected_operations", "orrery_memory_budget_rejections"]
)
def test_declared_lazy_alarm_family_requires_an_observed_sample(
    family: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    page = HEALTHY.replace("# EOF", f"# TYPE {family} counter\n# EOF")
    with pytest.raises(ValueError, match="missing declared family samples"):
        drift_with(monkeypatch, page).sample()


@pytest.mark.parametrize(
    "line",
    [
        "# TYPE orrery_http_requests counter",
        "# TYPE orrery_ingest_requests counter",
        "# TYPE orrery_memory_budget_reserved_bytes gauge",
        "# TYPE orrery_writer_insert_retries counter",
        'orrery_memory_budget_reserved_bytes{budget="ingest"} 0',
        'orrery_memory_budget_reserved_bytes{budget="read"} 0',
        "orrery_writer_insert_retries_total 0",
        "# EOF",
    ],
)
def test_missing_required_exported_telemetry_fails_closed(
    line: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    with pytest.raises(ValueError, match="metrics"):
        drift_with(monkeypatch, HEALTHY.replace(line + "\n", "")).sample()


@pytest.mark.parametrize("family", ["orrery_http_requests_total", "orrery_ingest_requests_total"])
def test_empty_traffic_family_cannot_fake_observed_controls(
    family: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    page = "\n".join(line for line in HEALTHY.splitlines() if not line.startswith(family)) + "\n"
    with pytest.raises(ValueError, match="observed traffic"):
        drift_with(monkeypatch, page).sample()


@pytest.mark.parametrize("value", ["-1", "NaN", "+Inf", "0.5"])
@pytest.mark.parametrize(
    "sample",
    ["orrery_writer_insert_retries_total", 'orrery_memory_budget_reserved_bytes{budget="ingest"}'],
)
def test_invalid_counter_or_byte_gauge_cannot_disappear_into_a_sum(
    value: str,
    sample: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    with pytest.raises(ValueError, match="invalid counter or byte gauge"):
        drift_with(monkeypatch, HEALTHY.replace(sample + " 0", sample + " " + value)).sample()


def test_counter_reset_is_an_alarm_instead_of_a_new_healthy_baseline(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    changed = HEALTHY.replace(
        "orrery_writer_insert_retries_total 0", "orrery_writer_insert_retries_total 1"
    )
    drift = drift_with(monkeypatch, HEALTHY, changed, HEALTHY)
    assert drift.sample() == []
    assert drift.sample() == ["writer_insert_retries rose to 1"]
    assert drift.sample() == ["writer_insert_retries decreased to 0"]


@pytest.mark.parametrize(
    "page",
    [
        HEALTHY.replace(
            "orrery_writer_insert_retries counter", "orrery_writer_insert_retries gauge"
        ),
        HEALTHY.replace("# EOF", "broken sample\n# EOF"),
        HEALTHY.replace("# EOF", "# TYPE orrery_writer_insert_retries counter\n# EOF"),
    ],
)
def test_malformed_or_incompatible_metrics_fail_closed(
    page: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    with pytest.raises(ValueError, match="metrics"):
        drift_with(monkeypatch, page).sample()


HEALTHY_TRAFFIC = [
    ('orrery_http_requests_total{method="GET",route="/readyz",status="200"}', 9),
    ('orrery_ingest_requests_total{protocol="otlp-http-json",result="ok"}', 4),
]


def with_new_traffic(page: str) -> str:
    return page.replace(
        "# EOF",
        'orrery_http_requests_total{method="GET",route="/info",status="200"} 100\n'
        'orrery_ingest_requests_total{protocol="langsmith-batch",result="ok"} 100\n# EOF',
    )


@pytest.mark.parametrize(("series", "before"), HEALTHY_TRAFFIC)
def test_healthy_traffic_reset_cannot_hide_behind_other_series_increases(
    series: str,
    before: int,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    changed = with_new_traffic(HEALTHY.replace(f"{series} {before}", f"{series} 1"))
    drift = drift_with(monkeypatch, HEALTHY, changed)
    assert drift.sample() == []
    assert drift.sample() == ["HTTP/ingest counter series decreased or disappeared"]


@pytest.mark.parametrize(("series", "before"), HEALTHY_TRAFFIC)
def test_healthy_traffic_disappearance_cannot_hide_behind_new_series(
    series: str,
    before: int,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    changed = with_new_traffic(HEALTHY.replace(f"{series} {before}\n", ""))
    drift = drift_with(monkeypatch, HEALTHY, changed)
    assert drift.sample() == []
    assert drift.sample() == ["HTTP/ingest counter series decreased or disappeared"]


def test_healthy_traffic_increases_and_new_series_are_not_alarms(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    changed = with_new_traffic(HEALTHY)
    for series, before in HEALTHY_TRAFFIC:
        changed = changed.replace(f"{series} {before}", f"{series} {before + 3}")
    drift = drift_with(monkeypatch, HEALTHY, changed)
    assert drift.sample() == []
    assert drift.sample() == []


@pytest.mark.parametrize("earlier", ["0", "1", "NaN", "-1"])
@pytest.mark.parametrize(
    "series",
    ["orrery_writer_insert_retries_total", 'orrery_memory_budget_reserved_bytes{budget="ingest"}'],
)
def test_duplicate_samples_cannot_overwrite_an_alarm_or_invalid_value(
    earlier: str,
    series: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    page = HEALTHY.replace(f"{series} 0", f"{series} {earlier}\n{series} 0")
    with pytest.raises(ValueError, match="duplicate samples"):
        drift_with(monkeypatch, page).sample()


ALARM_FAMILIES = {
    "orrery_writer_insert_retries_total": ("writer_insert_retries", ""),
    "orrery_ingest_rejected_operations_total": ("ingest_rejected", '{reason="schema"}'),
    "orrery_memory_budget_rejections_total": ("memory_budget_rejections", '{budget="ingest"}'),
}


def alarm_page(family: str) -> str:
    if family == "orrery_writer_insert_retries_total":
        return HEALTHY.replace(family + " 0", family + " 1")
    labels = ALARM_FAMILIES[family][1]
    return HEALTHY.replace(
        "# EOF", f"# TYPE {family.removesuffix('_total')} counter\n{family}{labels} 1\n# EOF"
    )


@pytest.mark.parametrize("family", ALARM_FAMILIES)
@pytest.mark.parametrize("suffix", [" ", "\t", " unexpected"])
def test_metric_identity_malformed_keys_cannot_poison_alarm_totals(
    family: str,
    suffix: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    page = alarm_page(family).replace("# EOF", f"{family}{suffix} NaN\n# EOF")
    with pytest.raises(ValueError, match="malformed sample key"):
        drift_with(monkeypatch, page).sample()


@pytest.mark.parametrize(
    "suffix",
    [
        "{broken}",
        "{reason=oops}",
        '{reason="unterminated}',
        r'{reason="bad\q"}',
        '{reason="ok"}tail',
    ],
)
def test_metric_identity_rejects_malformed_labels_and_outside_tokens(
    suffix: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    page = HEALTHY.replace("# EOF", f"orrery_writer_insert_retries_total{suffix} 0\n# EOF")
    with pytest.raises(ValueError, match="malformed sample key"):
        drift_with(monkeypatch, page).sample()


@pytest.mark.parametrize("family", ALARM_FAMILIES)
def test_metric_identity_prefix_lookalikes_do_not_poison_real_alarms(
    family: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    page = alarm_page(family).replace("# EOF", f"{family}:unrelated NaN\n# EOF")
    drift = drift_with(monkeypatch, page)
    assert drift.sample() == [f"{ALARM_FAMILIES[family][0]} rose to 1"]


def test_metric_identity_keeps_escaped_label_values(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    key = r'lab_escape_probe{label="comma, quote\" slash\\ line\n brace{} space"}'
    page = HEALTHY.replace("# EOF", key + " 0\n# EOF")
    assert drift_with(monkeypatch, page).sample() == []


@pytest.mark.parametrize(
    ("old", "new"),
    [
        (
            'orrery_http_requests_total{method="GET",route="/readyz",status="200"} 9',
            'orrery_http_requests_total{method="GET",route="/readyz"} 9',
        ),
        (
            'orrery_http_requests_total{method="GET",route="/readyz",status="200"} 9',
            'orrery_http_requests_total{method="GET",route="/readyz",'
            'status="200",otherstatus="500"} 9',
        ),
        (
            'orrery_ingest_requests_total{protocol="otlp-http-json",result="ok"} 4',
            'orrery_ingest_requests_total{protocol="otlp-http-json"} 4',
        ),
        (
            'orrery_ingest_requests_total{protocol="otlp-http-json",result="ok"} 4',
            'orrery_ingest_requests_total{protocol="otlp-http-json",'
            'result="ok",otherresult="decode"} 4',
        ),
        (
            "orrery_writer_insert_retries_total 0",
            "orrery_writer_insert_retries_total 0\n"
            'orrery_writer_insert_retries_total{reason="bad"} 0',
        ),
        (
            'orrery_memory_budget_reserved_bytes{budget="ingest"} 0',
            'orrery_memory_budget_reserved_bytes{budget="ingest"} 0\n'
            "orrery_memory_budget_reserved_bytes{} 0",
        ),
    ],
)
def test_metric_identity_requires_the_producer_label_schema(
    old: str,
    new: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    with pytest.raises(ValueError, match="incompatible labels"):
        drift_with(monkeypatch, HEALTHY.replace(old, new)).sample()


def test_metric_identity_rejects_duplicate_label_names(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    page = HEALTHY.replace(
        "# EOF",
        'orrery_http_requests_total{method="GET",route="/info",status="200",status="500"} 0\n# EOF',
    )
    with pytest.raises(ValueError, match="duplicate labels"):
        drift_with(monkeypatch, page).sample()


def test_metric_identity_detects_duplicate_series_with_reordered_labels(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    page = HEALTHY.replace(
        "# EOF", 'orrery_http_requests_total{status="200",route="/readyz",method="GET"} 0\n# EOF'
    )
    with pytest.raises(ValueError, match="duplicate samples"):
        drift_with(monkeypatch, page).sample()


def test_metric_identity_requires_a_numeric_http_status(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    with pytest.raises(ValueError, match="incompatible HTTP status"):
        drift_with(monkeypatch, HEALTHY.replace('status="200"', 'status="500broken"')).sample()


@pytest.mark.parametrize("label", ['method="GET"', 'result="ok"'])
def test_metric_identity_rejects_empty_required_labels(
    label: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    name = label.partition("=")[0]
    with pytest.raises(ValueError, match="incompatible labels"):
        drift_with(monkeypatch, HEALTHY.replace(label, name + '=""')).sample()
