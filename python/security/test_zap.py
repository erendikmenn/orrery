import json
from http.server import BaseHTTPRequestHandler

import pytest

from security.contracts import ROOT
from security.zap import bridge_server, canonical_url, check_expected_findings, unexpected_alerts


def test_scanner_allowlist_never_hides_html_high_risk_or_tenant_paths() -> None:
    allowlist = json.loads((ROOT / "security/zap/allowlist.json").read_text())
    alert = {
        "pluginid": "10021",
        "name": "nosniff",
        "riskdesc": "Low (Medium)",
        "instances": [{"uri": "http://target/healthz"}],
    }
    report = {"site": [{"alerts": [alert]}]}
    assert not unexpected_alerts(report, allowlist, {"/healthz": "application/json"})
    assert unexpected_alerts(report, allowlist, {"/healthz": "text/html"})
    alert["riskdesc"] = "High (High)"
    assert unexpected_alerts(report, allowlist, {"/healthz": "application/json"})
    alert["riskdesc"] = "Low (High)"
    alert["instances"] = [{"uri": "http://target/langsmith/runs/123"}]
    assert unexpected_alerts(report, allowlist, {"/langsmith/runs/123": "application/json"})


def test_two_bridges_run_at_once_on_ports_of_their_own() -> None:
    with (
        bridge_server(BaseHTTPRequestHandler) as first,
        bridge_server(BaseHTTPRequestHandler) as second,
    ):
        assert first.server_address[1] != second.server_address[1]


def test_bridge_query_normalization_is_order_and_encoding_independent() -> None:
    assert canonical_url("http://target/path?b=two%20words&a=1") == canonical_url(
        "/path?a=1&b=two+words"
    )


def test_zap_known_findings_fail_on_new_rules_new_paths_or_unexpected_passes() -> None:
    expected = {
        "expires": "2099-01-01",
        "rules": [
            {
                "id": "10021",
                "risk": "Low",
                "path_pattern": "/api/v1/datasets",
                "media_types": ["application/json"],
            }
        ],
    }
    findings = [
        {
            "rule": "10021",
            "risk": "Low (Medium)",
            "paths": ["/api/v1/datasets"],
            "media_types": ["application/json"],
        }
    ]
    check_expected_findings(findings, expected)
    with pytest.raises(RuntimeError, match="unexpected pass"):
        check_expected_findings([], expected)
    with pytest.raises(RuntimeError, match="new rule or path"):
        check_expected_findings([{"rule": "10021", "paths": ["/private"]}], expected)
    with pytest.raises(RuntimeError, match="new rule or path"):
        check_expected_findings(
            [{"rule": "99999", "paths": ["/api/v1/datasets"], "media_types": ["application/json"]}],
            expected,
        )

    with pytest.raises(RuntimeError, match="new rule or path"):
        check_expected_findings(
            [{"rule": "10021", "paths": ["/api/v1/datasets"], "media_types": ["text/html"]}],
            expected,
        )

    with pytest.raises(RuntimeError, match="new rule or path"):
        check_expected_findings([{**findings[0], "risk": "High (High)"}], expected)
