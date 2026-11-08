"""Pinned ZAP baseline of a contract-derived, read-only local surface.

ZAP never receives a real credential. The bridge gives its spider a link for
all documented GET operations and forwards only those paths to local-mode
orrery. Unknown paths fail closed. It does not synthesize security headers on
forwarded responses. The bridge index itself is omitted from alert evaluation.
"""

from __future__ import annotations

import html
import json
import re
import subprocess
import threading
from datetime import UTC, datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any
from urllib.parse import parse_qsl, urlencode, urlsplit

import httpx

from security.contracts import ROOT, inventory
from security.stack import Stack
from security.test_isolation import build


def bridge_server(handler: type[BaseHTTPRequestHandler]) -> ThreadingHTTPServer:
    """The scanner gets the URL on its command line, so it needs no port known in advance."""
    return ThreadingHTTPServer(("0.0.0.0", 0), handler)


def canonical_url(url: str) -> str:
    parsed = urlsplit(url)
    query = urlencode(sorted(parse_qsl(parsed.query)))
    return parsed.path + ("?" + query if query else "")


def unexpected_alerts(
    report: dict[str, Any], allowlist: dict[str, Any], forwarded: dict[str, str]
) -> list[dict[str, Any]]:
    findings = []
    for site in report.get("site", []):
        for alert in site.get("alerts", []):
            instances = [
                instance
                for instance in alert.get("instances", [])
                if canonical_url(instance["uri"]) in forwarded
            ]
            unexplained = []
            media_types = set()
            for instance in instances:
                path = urlsplit(instance["uri"]).path
                media = forwarded[canonical_url(instance["uri"])].split(";", 1)[0]
                if not any(
                    str(rule["id"]) == str(alert["pluginid"])
                    and media in rule["media_types"]
                    and re.fullmatch(rule["path_pattern"], path)
                    and alert["riskdesc"].startswith(rule["risk"])
                    for rule in allowlist["rules"]
                ):
                    unexplained.append(path)
                    media_types.add(media)
            if unexplained:
                findings.append(
                    {
                        "rule": alert["pluginid"],
                        "name": alert["name"],
                        "risk": alert["riskdesc"],
                        "paths": sorted(set(unexplained)),
                        "media_types": sorted(media_types),
                    }
                )
    return findings


def check_expected_findings(findings: list[dict[str, Any]], expected: dict[str, Any]) -> None:
    """Strict xfail semantics, separate from the reviewed allowlist.

    New rules/paths fail; a resolved known rule also fails until its exemption
    is removed. Reports retain the original failed findings in full.
    """
    if datetime.now(UTC).date().isoformat() > expected["expires"]:
        raise RuntimeError("the ZAP expected finding expired; review B3-F004")
    seen = set()
    for finding in findings:
        match = next((rule for rule in expected["rules"] if rule["id"] == finding["rule"]), None)
        if (
            match is None
            or not finding.get("risk", "").startswith(match["risk"])
            or not finding.get("media_types")
            or not set(finding["media_types"]).issubset(match["media_types"])
            or not all(re.fullmatch(match["path_pattern"], path) for path in finding["paths"])
        ):
            raise RuntimeError("ZAP reported a new rule or path; inspect findings.json")
        seen.add(finding["rule"])
    if seen != {rule["id"] for rule in expected["rules"]}:
        raise RuntimeError("ZAP unexpected pass: remove the resolved expected finding")


def run(stack: Stack) -> None:
    tenant = stack.tenants[0]
    paths = set()
    for operation in inventory():
        if operation.method != "GET" or operation.p2 or "attachments" in operation.path:
            continue
        if operation.parameters:
            path, _ = build(operation, operation.parameters[0], tenant, False)
        else:
            path = operation.path
        paths.add(path)
    paths.update(("/healthz", "/readyz", "/metrics"))
    paths = {canonical_url(path) for path in paths}
    forwarded: dict[str, str] = {}
    index = (
        "<!doctype html><title>Security baseline routes</title>"
        + "".join(
            f'<a href="{html.escape(path)}">{html.escape(path)}</a>' for path in sorted(paths)
        )
    ).encode()

    class Bridge(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: Any) -> None:
            pass

        def do_GET(self) -> None:
            if self.path == "/":
                self.send_response(200)
                self.send_header("Content-Type", "text/html")
                self.end_headers()
                self.wfile.write(index)
                return
            if canonical_url(self.path) not in paths:
                self.send_response(404)
                self.end_headers()
                return
            with httpx.Client(trust_env=False, timeout=20) as client:
                response = client.get(
                    stack.local_endpoint + self.path,
                    headers={
                        "x-api-key": tenant.keys["valid"],
                        "X-Workspace-Id": tenant.ids["workspace_id"],
                        "X-Tenant-Id": tenant.ids["workspace_id"],
                    },
                )
            forwarded[canonical_url(self.path)] = response.headers.get("content-type", "")
            self.send_response_only(response.status_code)
            for key, value in response.headers.items():
                if key not in ("connection", "transfer-encoding", "content-encoding"):
                    self.send_header(key, value)
            self.end_headers()
            self.wfile.write(response.content)

    server = bridge_server(Bridge)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    output = stack.directory / "zap"
    output.mkdir(mode=0o777)
    output.chmod(0o777)
    image = (ROOT / "security/zap/image.txt").read_text().strip()
    name = stack.project + "-zap"
    try:
        # No -e arguments: scanner receives no host credentials or environment.
        result = subprocess.run(
            [
                "docker",
                "run",
                "--rm",
                "--name",
                name,
                "--add-host",
                "host.docker.internal:host-gateway",
                "--cap-drop",
                "ALL",
                "--security-opt",
                "no-new-privileges",
                "--memory",
                "2g",
                "--cpus",
                "2",
                "-v",
                f"{output}:/zap/wrk:rw",
                image,
                "zap-baseline.py",
                "--autooff",
                "-s",
                "-m",
                "1",
                "-T",
                "5",
                "-J",
                "report.json",
                "-r",
                "report.html",
                "-t",
                f"http://host.docker.internal:{port}/",
            ],
            cwd=ROOT,
            capture_output=True,
            timeout=600,
            check=False,
        )
        (output / "scanner.log").write_bytes(result.stdout + result.stderr)
        if result.returncode not in (0, 1, 2) or not (output / "report.json").exists():
            raise RuntimeError(f"ZAP did not complete; inspect {output / 'scanner.log'}")
        findings = unexpected_alerts(
            json.loads((output / "report.json").read_text()),
            json.loads((ROOT / "security/zap/allowlist.json").read_text()),
            forwarded,
        )
        (output / "routes.json").write_text(
            json.dumps(
                {
                    "expected": sorted(paths),
                    "forwarded": forwarded,
                    "missing": sorted(paths - forwarded.keys()),
                },
                indent=2,
            )
            + "\n"
        )
        if paths - forwarded.keys():
            raise RuntimeError(
                f"ZAP did not visit every seeded route; see {output / 'routes.json'}"
            )
        (output / "findings.json").write_text(json.dumps(findings, indent=2) + "\n")
        expected = json.loads((ROOT / "security/zap/expected-findings.json").read_text())
        check_expected_findings(findings, expected)
        (output / "result.json").write_text(
            json.dumps(
                {
                    "unexpected": 0,
                    "strict_expected_failures": len(findings),
                    "finding": expected["finding"],
                    "expires": expected["expires"],
                },
                indent=2,
            )
            + "\n"
        )
        print(
            f"ZAP: {len(findings)} strict expected failures ({expected['finding']}), "
            f"no new findings; report: {output}"
        )
    finally:
        subprocess.run(["docker", "rm", "-f", name], capture_output=True, check=False)
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def main() -> None:
    stack = Stack()
    try:
        stack.start()
        run(stack)
    finally:
        stack.close()


if __name__ == "__main__":
    main()
