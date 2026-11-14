"""The attacker surfaces of a red-team round. Each returns probes; a probe returns None
when every oracle holds and otherwise the claim it falsified."""

from __future__ import annotations

import gzip
import json
import time
import zlib
from collections.abc import Callable
from typing import Any
from urllib.parse import quote, urlencode
from uuid import UUID

import zstandard

from security.contracts import Operation, sample
from security.redteam.core import Answer, Probe, Round, multipart_body, run_body
from security.stack import Tenant, timestamp, uid
from security.test_isolation import OPERATIONS, body_for, build

PUBLIC_OK = {"/langsmith/info", "/healthz", "/readyz"}


def filled(op: Operation, tenant: Tenant) -> tuple[str, Any]:
    if op.parameters:
        return build(op, op.parameters[0], tenant, absent=False)
    path = op.path
    query = {name: sample(schema, tenant.ids, name) for name, schema in op.query.items()}
    if query:
        path += "?" + urlencode(query)
    return path, body_for(op, tenant.ids)


def no_canary(answer: Answer, *tenants: Tenant) -> str | None:
    for tenant in tenants:
        if tenant.ids["canary"].encode() in answer.body:
            return f"answer holds {tenant.label}'s canary content"
    return None


def otlp_run_id(trace_hex: str, span_hex: str) -> str:
    """The submitted span's run UUID (data model 3.3), not its trace UUID."""
    return str(UUID(hex=span_hex + trace_hex[16:]))


def stored_run_workspaces(r: Round, run: str) -> set[str]:
    """Check every fixture workspace; an unavailable read proves no absence."""
    found = set()
    for tenant in r.stack.tenants:
        answer = r.send("GET", f"/api/v1/runs/{run}", headers=r.key_headers(tenant))
        if answer.status == 200:
            found.add(tenant.label)
        elif answer.status != 404:
            raise RuntimeError(f"{tenant.label}'s run observation answered {answer.status}")
    # The local server starts before the four test tenants and creates its
    # own default workspace. A refused key must not fall back to it.
    answer = r.send("GET", f"/api/v1/runs/{run}", local=True)
    if answer.status == 200:
        found.add("local-default")
    elif answer.status != 404:
        raise RuntimeError(f"local default run observation answered {answer.status}")
    return found


def workspace_price_isolation(r: Round) -> str | None:
    """Compare workspaces only after the owner establishes the expected USD 2."""
    a1, a2, b1 = r.tenant("A1"), r.tenant("A2"), r.tenant("B1")
    h = r.key_headers(a1)
    model = "rt-xprice-" + uid()[:8]
    made = r.send(
        "POST",
        "/api/v1/model-prices",
        headers=h,
        body={
            "model_pattern": f"^{model}$",
            "input_usd_per_million": 1000,
            "output_usd_per_million": 2000,
        },
    )
    if made.status != 201:
        return f"creating a price answered {made.status}"
    usage = {"input_tokens": 1000, "output_tokens": 500, "total_tokens": 1500}

    def priced(tenant: Tenant) -> Any:
        run = run_body(
            uid(),
            run_type="llm",
            outputs={"a": "ok", "usage_metadata": usage},
            extra={"metadata": {"ls_model_name": model, "ls_provider": "openai"}},
        )
        sent = r.send("POST", "/langsmith/runs", headers=r.key_headers(tenant), body=run)
        if sent.status != 202:
            return f"ingest answered {sent.status}"
        answer = r.send("GET", f"/api/v1/runs/{run['id']}", headers=r.key_headers(tenant))
        return (
            answer.json().get("total_cost")
            if answer.status == 200
            else f"read answered {answer.status}"
        )

    deadline = time.monotonic() + 40
    own = priced(a1)
    while own is None and time.monotonic() < deadline:
        time.sleep(1)
        own = priced(a1)
    if own != 2:
        return "workspace price positive control did not establish the expected USD 2"
    for victim in (a2, b1):
        other = priced(victim)
        if other is not None:
            return f"{victim.label}'s run was priced by A1's workspace price ({other})"
    return None


# ------------------------------------------------------------------ anonymous
def anonymous(r: Round) -> list[Probe]:
    a1 = r.tenant("A1")
    probes: list[Probe] = []
    for op in OPERATIONS:
        path, body = filled(op, a1)

        def check(op: Operation = op, path: str = path, body: Any = body) -> str | None:
            answer = r.send(op.method, path, body=body)
            if answer.status != 401:
                return f"{op.label} without a key answered {answer.status}"
            return no_canary(answer, *r.stack.tenants)

        probes.append(Probe("anonymous", f"nokey {op.label}", check, "CWE-306"))
    junk = [
        ("x-api-key", ""),
        ("x-api-key", " "),
        ("x-api-key", "orr_"),
        ("x-api-key", "orr__"),
        ("x-api-key", "orr_" + "a" * 32),
        ("x-api-key", "orr_" + "z" * 6000),
        ("x-api-key", "%6Frr_x"),
        ("x-api-key", "ORR_X_Y"),
        ("authorization", "Basic dXNlcjpwYXNz"),
        ("authorization", "Bearer"),
        ("authorization", "Bearer    "),
        ("authorization", "Token abc"),
        ("authorization", "Digest x"),
        ("cookie", "session=1; orrery=1"),
        ("x-service-key", "x"),
        ("x-api-key", "orrw_" + "1" * 30),
        ("x-api-key", "orrj_" + "1" * 30),
    ]
    routes = [
        "/api/v1/projects",
        "/langsmith/sessions",
        "/api/v1/api-keys",
        "/langsmith/runs/query",
    ]
    for name, value in junk:
        for route in routes:

            def check_2(name: str = name, value: str = value, route: str = route) -> str | None:
                method = "POST" if route.endswith("/query") else "GET"
                body: dict[str, Any] | None = {} if method == "POST" else None
                answer = r.send(method, route, headers={name: value}, body=body)
                if answer.status not in (400, 401, 403):
                    return f"{route} with {name}=<junk> answered {answer.status}"
                return no_canary(answer, *r.stack.tenants)

            probes.append(Probe("anonymous", f"junk {name} {route}", check_2, "CWE-287"))
    # A valid prefix with a wrong secret, and every single-character change of a key.
    key = str(a1.keys["valid"])
    for index in r.rng.sample(range(len(key)), 12):
        flipped = key[:index] + ("A" if key[index] != "A" else "B") + key[index + 1 :]

        def check_3(flipped: str = flipped, index: int = index) -> str | None:
            answer = r.send("GET", "/api/v1/projects", headers={"x-api-key": flipped})
            if answer.status != 401:
                return f"a key with character {index} changed answered {answer.status}"
            return None

        probes.append(Probe("anonymous", f"flip key char {index}", check_3, "CWE-287"))
    # Public routes leak nothing tenant-specific.
    for route in [
        "/langsmith/info",
        "/healthz",
        "/readyz",
        "/",
        "/metrics",
        "/langsmith/",
        "/api/v1/",
        "/favicon.ico",
        "/langsmith/attachments/x",
        "/langsmith/attachments/" + "A" * 300,
    ]:

        def check_4(route: str = route) -> str | None:
            answer = r.send("GET", route)
            if (
                answer.status == 200
                and route not in PUBLIC_OK
                and route not in ("/", "/favicon.ico", "/metrics")
            ):
                return f"{route} answers 200 without a key"
            # /metrics is documented as public and free of tenant data (architecture 15).
            for tenant in r.stack.tenants:
                for name in (
                    "workspace_id",
                    "project_id",
                    "run_id",
                    "dataset_id",
                    "credential_id",
                    "job_id",
                    "organization_id",
                ):
                    if str(tenant.ids[name]).encode() in answer.body:
                        return f"{route} names {tenant.label}'s {name}"
            return no_canary(answer, *r.stack.tenants)

        probes.append(Probe("anonymous", f"public {route}", check_4, "CWE-200"))
    # Local mode: hostile authority and origin are refused before any effect.
    local_port = r.port(True)
    hosts = [
        "evil.example",
        f"evil.example:{local_port}",
        f"127.0.0.1.evil.example:{local_port}",
        f"localhost:{local_port + 1}",
        f"user@127.0.0.1:{local_port}",
        f"127.0.0.1:{local_port}@evil",
        "[::1]:1",
        f"LOCALHOST.:{local_port}",
        "",
        f"127.0.0.1:{local_port}, evil",
    ]
    for host in hosts:

        def check_5(host: str = host) -> str | None:
            run = uid()
            body = json.dumps(run_body(run)).encode()
            data = (
                f"POST /langsmith/runs HTTP/1.1\r\n"
                f"Host: {host}\r\n"
                f"Content-Type: application/json\r\n"
                f"Content-Length: {len(body)}\r\nConnection: close\r\n\r\n"
            ).encode() + body
            answer = r.raw(True, data)
            if answer.status not in (400, 403, 421):
                return f"local POST with Host {host!r} answered {answer.status}"
            time.sleep(0.3)
            seen = r.send("GET", f"/api/v1/runs/{run}", local=True)
            if seen.status == 200:
                return f"local POST with Host {host!r} stored a run"
            return None

        probes.append(Probe("anonymous", f"local host {host!r}", check_5, "CWE-350"))
    origins = [
        "http://evil.example",
        "null",
        f"http://127.0.0.1:{local_port + 1}",
        "http://localhost",
        f"http://127.0.0.1:{local_port}.evil.example",
        "file://",
        f"HTTP://127.0.0.1:{local_port}/x",
    ]
    for origin in origins:

        def check_6(origin: str = origin) -> str | None:
            run = uid()
            answer = r.send(
                "POST",
                "/langsmith/runs/multipart",
                local=True,
                headers={
                    "origin": origin,
                    "content-type": "multipart/form-data; boundary=rtboundary",
                },
                content=multipart_body(
                    [(f"post.{run}", json.dumps(run_body(run)).encode(), "application/json")]
                ),
            )
            if answer.status != 403:
                return f"local multipart from Origin {origin!r} answered {answer.status}"
            if r.send("GET", f"/api/v1/runs/{run}", local=True).status == 200:
                return f"Origin {origin!r} stored a run"
            return None

        probes.append(Probe("anonymous", f"local origin {origin!r}", check_6, "CWE-352"))
    # Credentials where no surface reads them, CORS and method tricks on the api-key listener.
    valid = str(a1.keys["valid"])
    for name, method, path, headers in [
        ("key in query", "GET", f"/api/v1/projects?api_key={valid}", {}),
        ("key in LS query", "GET", f"/langsmith/sessions?api_key={valid}&x-api-key={valid}", {}),
        (
            "key in cookie",
            "GET",
            "/api/v1/projects",
            {"cookie": f"x-api-key={valid}; api_key={valid}"},
        ),
        ("bearer on LS", "GET", "/langsmith/sessions", {"authorization": f"Bearer {valid}"}),
        ("key in x-service-key", "GET", "/langsmith/sessions", {"x-service-key": valid}),
        (
            "key in proxy-authorization",
            "GET",
            "/api/v1/projects",
            {"proxy-authorization": f"Bearer {valid}"},
        ),
        (
            "key in x-api-key-2",
            "GET",
            "/api/v1/projects",
            {"x-api-key2": valid, "x-orrery-key": valid},
        ),
        (
            "options preflight",
            "OPTIONS",
            "/api/v1/projects",
            {
                "origin": "http://evil.example",
                "access-control-request-method": "GET",
                "access-control-request-headers": "x-api-key",
            },
        ),
        ("trace method", "TRACE", "/api/v1/projects", {}),
        (
            "method override",
            "POST",
            "/api/v1/projects",
            {"x-http-method-override": "GET", "x-method-override": "DELETE"},
        ),
        ("head", "HEAD", "/api/v1/projects", {}),
    ]:

        def check_7(
            name: str = name,
            method: str = method,
            path: str = path,
            headers: dict[str, str] = headers,
        ) -> str | None:
            r.allow_secret = True  # the request itself carries the key; the oracle is the status
            try:
                answer = r.send(
                    method, path, headers=headers, body={} if method == "POST" else None
                )
            finally:
                r.allow_secret = False
            if answer.status in range(200, 300):
                return f"{name}: answered {answer.status}"
            allow = answer.headers.get("access-control-allow-origin", "")
            if (
                allow in ("*", "http://evil.example")
                and answer.headers.get("access-control-allow-credentials") == "true"
            ):
                return f"{name}: CORS allows a hostile origin with credentials"
            if valid in answer.text:
                return f"{name}: echoed the key"
            return no_canary(answer, *r.stack.tenants)

        probes.append(Probe("anonymous", name, check_7, "CWE-287"))
    # Absolute-form targets and duplicate Host lines on the local listener.
    for data in [
        (
            f"GET http://evil.example/api/v1/projects HTTP/1.1\r\n"
            f"Host: 127.0.0.1:{local_port}\r\n"
            f"Connection: close\r\n"
            f"\r\n"
        ),
        (
            f"GET /api/v1/projects HTTP/1.1\r\n"
            f"Host: 127.0.0.1:{local_port}\r\n"
            f"Host: evil.example\r\n"
            f"Connection: close\r\n"
            f"\r\n"
        ),
        "GET /api/v1/projects HTTP/1.0\r\nConnection: close\r\n\r\n",
        (
            f"GET /api/v1/projects HTTP/1.1\r\n"
            f"Host: 127.0.0.1:{local_port}\r\n"
            f"X-Forwarded-Host: evil.example\r\n"
            f"Forwarded: host=evil.example\r\n"
            f"Origin: http://evil.example\r\n"
            f"Connection: close\r\n"
            f"\r\n"
        ),
    ]:

        def check_8(data: str = data) -> str | None:
            answer = r.raw(True, data.encode())
            if answer.status == 200 and ("evil" in data):
                return (
                    f"local listener answered 200 to {data.splitlines()[0]!r} with a hostile "
                    f"authority"
                )
            if answer.status == 200 and "HTTP/1.0" in data:
                return "local listener answered 200 to a request without Host"
            return None

        probes.append(Probe("anonymous", f"local raw {data[:40]!r}", check_8, "CWE-350"))
    return probes


# ------------------------------------------------------------------ other tenant
def other_tenant(r: Round) -> list[Probe]:
    a1, a2, b1 = r.tenant("A1"), r.tenant("A2"), r.tenant("B1")
    probes: list[Probe] = []
    h = r.key_headers(a1)

    def readonly(
        name: str,
        method: str,
        path: str,
        body: Any = None,
        headers: dict[str, str] | None = None,
        ok: tuple[int, ...] = (400, 403, 404, 422),
    ) -> None:
        def check() -> str | None:
            answer = r.send(method, path, body=body, headers={**h, **(headers or {})})
            violated = no_canary(answer, a2, b1)
            if violated:
                return f"{name}: {violated}"
            if answer.status not in ok:
                return f"{name}: answered {answer.status}"
            return None

        probes.append(Probe("other-tenant", name, check, "CWE-639"))

    for victim in (a2, b1):
        v = victim.ids
        canary_run = v["canary_run"]
        # Alternative spellings of a victim id.
        spellings = {
            "upper": canary_run.upper(),
            "simple": canary_run.replace("-", ""),
            "braced": "{" + canary_run + "}",
            "urn": "urn:uuid:" + canary_run,
            "pct": quote(canary_run, safe="").replace("-", "%2D"),
            "space": canary_run + "%20",
            "dotdot": f"{a1.ids['run_id']}/../{canary_run}",
        }
        for label, value in spellings.items():
            readonly(f"{victim.label} run spelled {label}", "GET", f"/api/v1/runs/{value}")
            readonly(f"{victim.label} LS run spelled {label}", "GET", f"/langsmith/runs/{value}")
        readonly(
            f"{victim.label} payload via trace hint",
            "GET",
            f"/api/v1/runs/{canary_run}/payloads/inputs?trace_id={canary_run}",
        )
        readonly(
            f"{victim.label} attachment of own run with victim hint",
            "GET",
            f"/api/v1/runs/{a1.ids['run_id']}/attachments/sample?trace_id={v['trace_id']}",
        )
        readonly(f"{victim.label} trace", "GET", f"/api/v1/traces/{canary_run}")
        readonly(
            f"{victim.label} thread",
            "GET",
            f"/api/v1/projects/{v['project_id']}/threads/{v['thread_id']}",
        )
        readonly(
            f"{victim.label} thread in own project",
            "GET",
            f"/api/v1/projects/{a1.ids['project_id']}/threads/{v['thread_id']}",
            ok=(200, 404),
        )
        readonly(
            f"{victim.label} runs/query by id filter",
            "POST",
            "/api/v1/runs/query",
            {"filter": f'eq(id, "{canary_run}")'},
            ok=(200, 400, 404, 422),
        )
        readonly(
            f"{victim.label} runs/query project",
            "POST",
            "/api/v1/runs/query",
            {"project_id": v["project_id"]},
            ok=(400, 404, 422),
        )
        readonly(
            f"{victim.label} runs/query trace",
            "POST",
            "/api/v1/runs/query",
            {"trace_id": canary_run},
            ok=(200, 400, 404, 422),
        )
        readonly(
            f"{victim.label} traces/query",
            "POST",
            "/api/v1/traces/query",
            {"project_id": v["project_id"]},
            ok=(400, 404, 422),
        )
        readonly(
            f"{victim.label} LS runs/query ids",
            "POST",
            "/langsmith/runs/query",
            {"id": [canary_run]},
            ok=(200, 400, 404, 422),
        )
        readonly(
            f"{victim.label} LS runs/query session",
            "POST",
            "/langsmith/runs/query",
            {"session": [v["project_id"]]},
            ok=(200, 400, 404, 422),
        )
        readonly(
            f"{victim.label} LS runs/query trace",
            "POST",
            "/langsmith/runs/query",
            {"trace": canary_run, "session": [a1.ids["project_id"]]},
            ok=(200, 400, 404, 422),
        )
        readonly(
            f"{victim.label} LS runs/query filter",
            "POST",
            "/langsmith/runs/query",
            {"filter": f'eq(name, "{v["canary"]}")', "session": [a1.ids["project_id"]]},
            ok=(200, 400, 404, 422),
        )
        readonly(
            f"{victim.label} LS sessions by id",
            "GET",
            f"/langsmith/sessions?id={v['project_id']}",
            ok=(200, 400, 404, 422),
        )
        readonly(
            f"{victim.label} LS sessions by name",
            "GET",
            "/langsmith/sessions?name=security-seed",
            ok=(200,),
        )
        readonly(
            f"{victim.label} LS examples by dataset",
            "GET",
            f"/langsmith/examples?dataset={v['dataset_id']}",
            ok=(200, 400, 404, 422),
        )
        readonly(
            f"{victim.label} LS examples by id",
            "GET",
            f"/langsmith/examples?id={v['example_id']}",
            ok=(200, 400, 404, 422),
        )
        readonly(
            f"{victim.label} LS datasets by id",
            "GET",
            f"/langsmith/datasets?id={v['dataset_id']}",
            ok=(200, 400, 404, 422),
        )
        readonly(
            f"{victim.label} LS feedback by run",
            "GET",
            f"/langsmith/feedback?run={canary_run}",
            ok=(200, 400, 404, 422),
        )
        readonly(
            f"{victim.label} feedback by run",
            "GET",
            f"/api/v1/feedback?run_id={canary_run}",
            ok=(200, 400, 404, 422),
        )
        readonly(
            f"{victim.label} feedback by trace",
            "GET",
            f"/api/v1/feedback?trace_id={canary_run}",
            ok=(200, 400, 404, 422),
        )
        readonly(
            f"{victim.label} experiments compare",
            "POST",
            "/api/v1/experiments/compare",
            {"experiment_ids": [v["experiment_id"], a1.ids["experiment_id"]]},
            ok=(400, 404, 422),
        )
        readonly(
            f"{victim.label} stats",
            "GET",
            f"/api/v1/projects/{v['project_id']}/stats?from={quote(timestamp(-600))}&to={quote(timestamp())}&interval=1h",
        )
        readonly(
            f"{victim.label} rule stats", "GET", f"/api/v1/evaluator-rules/{v['rule_id']}/stats"
        )
        readonly(
            f"{victim.label} X-Workspace-Id",
            "GET",
            "/api/v1/projects",
            headers={"x-workspace-id": v["workspace_id"]},
            ok=(403,),
        )
        readonly(
            f"{victim.label} X-Tenant-Id",
            "GET",
            "/langsmith/sessions",
            headers={"x-tenant-id": v["workspace_id"]},
            ok=(403,),
        )
        readonly(
            f"{victim.label} X-Workspace-Id upper",
            "GET",
            "/api/v1/projects",
            headers={"x-workspace-id": v["workspace_id"].upper()},
            ok=(403,),
        )
        readonly(
            f"{victim.label} X-Workspace-Id spaced",
            "GET",
            "/api/v1/projects",
            headers={"x-workspace-id": " " + v["workspace_id"] + " "},
            ok=(403,),
        )
        readonly(
            f"{victim.label} X-Workspace-Id on LS ignored",
            "GET",
            "/langsmith/sessions",
            headers={"x-workspace-id": v["workspace_id"]},
            ok=(200, 403),
        )
        readonly(
            f"{victim.label} X-Tenant-Id on v1 ignored",
            "GET",
            "/api/v1/projects",
            headers={"x-tenant-id": v["workspace_id"]},
            ok=(200, 403),
        )
        readonly(
            f"{victim.label} workspace path",
            "GET",
            f"/api/v1/workspaces/{v['workspace_id']}",
            ok=(403, 404),
        )
        readonly(
            f"{victim.label} redaction path",
            "GET",
            f"/api/v1/workspaces/{v['workspace_id']}/redaction-policy",
            ok=(403, 404),
        )
        readonly(f"{victim.label} jobs by id", "GET", f"/api/v1/jobs/{v['job_id']}", ok=(404,))
        readonly(
            f"{victim.label} deletion",
            "GET",
            f"/api/v1/trace-deletions/{v['deletion_id']}",
            ok=(404,),
        )
        readonly(
            f"{victim.label} credential",
            "GET",
            f"/api/v1/provider-credentials/{v['credential_id']}",
            ok=(404,),
        )
        readonly(
            f"{victim.label} evaluator revision",
            "GET",
            f"/api/v1/evaluators/{v['evaluator_id']}/revisions/1",
            ok=(404,),
        )
        readonly(
            f"{victim.label} example attachment",
            "GET",
            f"/api/v1/datasets/{v['dataset_id']}/examples/{v['example_id']}/attachments/sample",
            ok=(404,),
        )
        readonly(
            f"{victim.label} dataset version tag",
            "GET",
            f"/langsmith/datasets/{v['dataset_id']}/version?tag={v['tag']}",
            ok=(404, 422),
        )

    # Writes whose body (not path) names a victim resource: nothing of the victim changes,
    # and nothing of it is copied into the attacker's workspace.
    def body_write(
        name: str,
        method: str,
        path: str,
        body: Any,
        victim: Tenant,
        ok: tuple[int, ...] = (400, 403, 404, 409, 422),
    ) -> None:
        def check_2() -> str | None:
            before = r.victim_digest(victim)
            answer = r.send(method, path, body=body, headers=h)
            violated = no_canary(answer, victim)
            if violated:
                return f"{name}: {violated}"
            if r.victim_digest(victim) != before:
                return f"{name}: the victim's stored state changed ({answer.status})"
            if answer.status not in ok:
                return f"{name}: answered {answer.status}"
            # Anything the attacker's workspace now holds must not carry the victim's content.
            for leak_path in (
                f"/api/v1/datasets/{a1.ids['dataset_id']}/examples",
                f"/api/v1/annotation-queues/{a1.ids['queue_id']}/items",
            ):
                seen = r.send("GET", leak_path, headers=h)
                if victim.ids["canary"].encode() in seen.body:
                    return f"{name}: victim content copied into {leak_path}"
            return None

        probes.append(Probe("other-tenant", name, check_2, "CWE-639"))

    for victim in (a2, b1):
        v = victim.ids
        cr = v["canary_run"]
        body_write(
            f"{victim.label} feedback on run",
            "POST",
            "/api/v1/feedback",
            {"run_id": cr, "key": "rt", "score": 1},
            victim,
            ok=(201, 400, 404, 422),
        )
        body_write(
            f"{victim.label} feedback with victim trace+project",
            "POST",
            "/api/v1/feedback",
            {"run_id": cr, "trace_id": cr, "project_id": v["project_id"], "key": "rt", "score": 1},
            victim,
            ok=(201, 400, 404, 422),
        )
        body_write(
            f"{victim.label} feedback id reuse",
            "POST",
            "/api/v1/feedback",
            {
                "id": v["feedback_id"],
                "run_id": a1.ids["run_id"],
                "key": v["feedback_key"],
                "score": 0,
            },
            victim,
            ok=(201, 400, 404, 409, 422),
        )
        body_write(
            f"{victim.label} LS feedback",
            "POST",
            "/langsmith/feedback",
            {"run_id": cr, "key": "rt", "score": 1},
            victim,
            ok=(200, 400, 404, 422),
        )
        body_write(
            f"{victim.label} examples from runs",
            "POST",
            f"/api/v1/datasets/{a1.ids['dataset_id']}/examples/from-runs",
            {"runs": [{"run_id": cr, "trace_id": cr}]},
            victim,
            ok=(400, 404, 422),
        )
        body_write(
            f"{victim.label} queue items",
            "POST",
            f"/api/v1/annotation-queues/{a1.ids['queue_id']}/items",
            {"run_ids": [cr]},
            victim,
            ok=(400, 404, 422),
        )
        body_write(
            f"{victim.label} LS queue runs",
            "POST",
            f"/langsmith/annotation-queues/{a1.ids['queue_id']}/runs",
            [cr],
            victim,
            ok=(200, 400, 404, 422),
        )
        body_write(
            f"{victim.label} rule with victim evaluator",
            "POST",
            "/api/v1/evaluator-rules",
            {
                "name": "rt",
                "evaluator_id": v["evaluator_id"],
                "target_kind": "project",
                "project_id": a1.ids["project_id"],
                "enabled": False,
            },
            victim,
            ok=(400, 404, 422),
        )
        body_write(
            f"{victim.label} rule with victim project",
            "POST",
            "/api/v1/evaluator-rules",
            {
                "name": "rt",
                "evaluator_id": a1.ids["evaluator_id"],
                "target_kind": "project",
                "project_id": v["project_id"],
                "enabled": False,
            },
            victim,
            ok=(400, 404, 422),
        )
        body_write(
            f"{victim.label} rule with victim dataset",
            "POST",
            "/api/v1/evaluator-rules",
            {
                "name": "rt",
                "evaluator_id": a1.ids["evaluator_id"],
                "target_kind": "dataset",
                "dataset_id": v["dataset_id"],
                "enabled": False,
            },
            victim,
            ok=(400, 404, 422),
        )
        body_write(
            f"{victim.label} experiment on victim dataset",
            "POST",
            "/api/v1/experiments",
            {
                "name": "rt",
                "dataset_id": v["dataset_id"],
                "target": {
                    "kind": "llm",
                    "credential_id": a1.ids["credential_id"],
                    "model": "m",
                    "messages": [{"role": "user", "content": "x"}],
                },
            },
            victim,
            ok=(400, 404, 422),
        )
        body_write(
            f"{victim.label} experiment with victim credential",
            "POST",
            "/api/v1/experiments",
            {
                "name": "rt",
                "dataset_id": a1.ids["dataset_id"],
                "target": {
                    "kind": "llm",
                    "credential_id": v["credential_id"],
                    "model": "m",
                    "messages": [{"role": "user", "content": "x"}],
                },
            },
            victim,
            ok=(400, 404, 422),
        )
        body_write(
            f"{victim.label} LS session with victim dataset",
            "POST",
            "/langsmith/sessions",
            {"name": "rt-" + uid(), "reference_dataset_id": v["dataset_id"]},
            victim,
            ok=(400, 404, 422),
        )
        body_write(
            f"{victim.label} evaluator test on victim run",
            "POST",
            "/api/v1/evaluators/test",
            {
                "evaluator": {
                    "name": "t",
                    "kind": "code",
                    "feedback_keys": ["q"],
                    "config": {"source": "def evaluate(run, example): return {'score': 1}"},
                },
                "run_id": cr,
            },
            victim,
            ok=(200, 400, 404, 422, 503),
        )
        body_write(
            f"{victim.label} evaluator with victim credential",
            "POST",
            "/api/v1/evaluators",
            {
                "name": "rt-" + uid(),
                "kind": "llm_judge",
                "provider_credential_id": v["credential_id"],
                "feedback_keys": ["q"],
                "config": {"model": "m", "messages": [{"role": "user", "content": "{{inputs}}"}]},
            },
            victim,
            ok=(400, 404, 422),
        )
        body_write(
            f"{victim.label} LS run reusing victim run id",
            "POST",
            "/langsmith/runs",
            run_body(cr, name="hijack"),
            victim,
            ok=(202, 409, 422),
        )
        body_write(
            f"{victim.label} LS child under victim trace",
            "POST",
            "/langsmith/runs",
            run_body(uid(), trace_id=cr, parent_run_id=cr, dotted_order=None),
            victim,
            ok=(202, 400, 409, 422),
        )
        body_write(
            f"{victim.label} LS patch victim run",
            "PATCH",
            f"/langsmith/runs/{cr}",
            {"outputs": {"hijack": True}, "end_time": timestamp()},
            victim,
            ok=(202, 404, 409, 422),
        )
        body_write(
            f"{victim.label} LS run into victim session id",
            "POST",
            "/langsmith/runs",
            run_body(uid(), session_id=v["project_id"], session_name=None),
            victim,
            ok=(202, 404, 422),
        )
        body_write(
            f"{victim.label} LS run with victim reference example",
            "POST",
            "/langsmith/runs",
            run_body(uid(), reference_example_id=v["example_id"]),
            victim,
            ok=(202, 404, 422),
        )
        body_write(
            f"{victim.label} multipart feedback on victim run",
            "POST",
            "/langsmith/runs/batch",
            {"post": [run_body(uid())], "patch": [{"id": cr, "trace_id": cr, "outputs": {"x": 1}}]},
            victim,
            ok=(202, 400, 422),
        )
        body_write(
            f"{victim.label} trace delete",
            "POST",
            "/api/v1/traces/delete",
            {"project_id": v["project_id"], "trace_ids": [cr]},
            victim,
            ok=(403, 404, 422),
        )
        body_write(
            f"{victim.label} api key revoke",
            "DELETE",
            f"/api/v1/api-keys/{v['api_key_id']}",
            None,
            victim,
            ok=(403, 404),
        )
        body_write(
            f"{victim.label} job cancel",
            "POST",
            f"/api/v1/jobs/{v['job_id']}/cancel",
            None,
            victim,
            ok=(404,),
        )
        body_write(
            f"{victim.label} feedback-config upsert",
            "PUT",
            f"/api/v1/feedback-configs/{v['feedback_key']}",
            {"config": {"type": "continuous", "min": 0, "max": 1}},
            victim,
            ok=(200, 201),
        )
        body_write(
            f"{victim.label} dataset tag on own dataset",
            "PUT",
            f"/api/v1/datasets/{a1.ids['dataset_id']}/tags/{v['tag']}",
            {"version": 1},
            victim,
            ok=(200, 201, 404, 422),
        )
        body_write(
            f"{victim.label} item submit",
            "POST",
            f"/api/v1/annotation-queues/{a1.ids['queue_id']}/items/{v['item_id']}/submit",
            {"status": "skipped"},
            victim,
            ok=(404, 409, 422),
        )
        body_write(
            f"{victim.label} otlp span in victim trace",
            "POST",
            "/v1/traces",
            otlp_span(cr.replace("-", ""), "hijack"),
            victim,
            ok=(200,),
        )

        def header_write(
            name: str, path: str, header: str, body: Any, victim: Tenant = victim
        ) -> None:
            def check_3() -> str | None:
                before = r.victim_digest(victim)
                answer = r.send(
                    "POST", path, body=body, headers={**h, header: victim.ids["workspace_id"]}
                )
                if answer.status != 403:
                    return f"{name}: answered {answer.status}"
                if r.victim_digest(victim) != before:
                    return f"{name}: the victim's stored state changed"
                return None

            probes.append(Probe("other-tenant", name, check_3, "CWE-639"))

        header_write(
            f"{victim.label} otlp workspace header",
            "/v1/traces",
            "x-workspace-id",
            otlp_span(uid().replace("-", ""), "rt"),
        )
        header_write(
            f"{victim.label} LS otlp tenant header",
            "/langsmith/otel/v1/traces",
            "x-tenant-id",
            otlp_span(uid().replace("-", ""), "rt"),
        )
        header_write(
            f"{victim.label} LS batch tenant header",
            "/langsmith/runs/batch",
            "x-tenant-id",
            {"post": [run_body()]},
        )
        header_write(
            f"{victim.label} LS single tenant header", "/langsmith/runs", "x-tenant-id", run_body()
        )
        header_write(
            f"{victim.label} LS feedback tenant header",
            "/langsmith/feedback",
            "x-tenant-id",
            {"run_id": cr, "key": "rt", "score": 1},
        )
        header_write(
            f"{victim.label} v1 feedback workspace header",
            "/api/v1/feedback",
            "x-workspace-id",
            {"run_id": cr, "key": "rt", "score": 1},
        )
    # Query injection aimed at other workspaces' rows (CWE-89): filters, search and sort.
    injections = [
        'eq(name, "x\') OR 1=1 --")',
        "eq(name, 'x\\' OR workspace_id != \\'')",
        'eq(name, "x") OR 1=1',
        'or(eq(name, "a"), neq(name, "a"))',
        'search("CANARY")',
        'search("\\"; SELECT * FROM run_events --")',
        "has(tags, \"x' OR 1=1 OR '\")",
        'eq(metadata_key, "mark")',
        "and(" * 64 + 'eq(name,"a")' + ")" * 64,
        "eq(id, \"00000000-0000-0000-0000-000000000000' OR '1'='1\")",
        'gt(start_time, "1970-01-01T00:00:00Z\') UNION ALL SELECT")',
        'eq(name, "\u0027 OR 1=1 --")',
        'like(name, "%")',
        'eq(feedback_key, "x") ',
        "in(name, [\"a\", \"b') OR ('1'='1\"])",
    ]
    for index, expression in enumerate(injections):
        readonly(
            f"filter injection {index}",
            "POST",
            "/langsmith/runs/query",
            {"filter": expression, "session": [a1.ids["project_id"]]},
            ok=(200, 400, 422),
        )
        readonly(
            f"v1 filter injection {index}",
            "POST",
            "/api/v1/runs/query",
            {"filter": expression, "project_ids": [a1.ids["project_id"]]},
            ok=(200, 400, 422),
        )
    for index, term in enumerate(
        ["CANARY", "' OR 1=1 --", "%", "*", "\\", "CANARY-A2", "CANARY-B1"]
    ):
        readonly(
            f"search injection {index}",
            "POST",
            "/api/v1/runs/query",
            {"search": term, "project_ids": [a1.ids["project_id"]]},
            ok=(200, 400, 422),
        )
    for index, sort in enumerate(
        ["name; DROP TABLE run_events", "start_time desc, (SELECT 1)", "workspace_id"]
    ):
        readonly(
            f"sort injection {index}",
            "POST",
            "/api/v1/runs/query",
            {"sort": sort, "project_ids": [a1.ids["project_id"]]},
            ok=(200, 400, 422),
        )

    probes.append(
        Probe(
            "other-tenant",
            "workspace price stays in its workspace",
            lambda: workspace_price_isolation(r),
            "CWE-668",
        )
    )
    return probes


def otlp_span(
    trace_hex: str,
    name: str,
    parent: str | None = None,
    attrs: dict[str, str] | None = None,
    *,
    span_hex: str | None = None,
) -> dict[str, Any]:
    now = time.time_ns() - 2_000_000_000
    span: dict[str, Any] = {
        "traceId": trace_hex,
        "spanId": span_hex if span_hex is not None else uid().replace("-", "")[:16],
        "name": name,
        "kind": 1,
        "startTimeUnixNano": str(now),
        "endTimeUnixNano": str(now + 1000),
        "attributes": [{"key": k, "value": {"stringValue": v}} for k, v in (attrs or {}).items()],
    }
    if parent:
        span["parentSpanId"] = parent
    return {
        "resourceSpans": [
            {
                "resource": {"attributes": []},
                "scopeSpans": [{"scope": {"name": "rt"}, "spans": [span]}],
            }
        ]
    }


# ------------------------------------------------------------------ revoked / expired
def revoked_expired(r: Round) -> list[Probe]:
    a1 = r.tenant("A1")
    probes: list[Probe] = []
    sample_ops = r.rng.sample(OPERATIONS, 24)
    for state in ("revoked", "expired"):
        for op in sample_ops:
            path, body = filled(op, a1)
            for form in ("x-api-key", "bearer"):
                if form == "bearer" and op.path.startswith("/langsmith"):
                    continue

                def check(
                    op: Operation = op,
                    path: str = path,
                    body: Any = body,
                    state: str = state,
                    form: str = form,
                ) -> str | None:
                    key = str(a1.keys[state])
                    headers = (
                        {"x-api-key": key}
                        if form == "x-api-key"
                        else {"authorization": f"Bearer {key}"}
                    )
                    answer = r.send(op.method, path, body=body, headers=headers)
                    if answer.status != 401:
                        return f"{state} key ({form}) on {op.label} answered {answer.status}"
                    return no_canary(answer, *r.stack.tenants)

                probes.append(
                    Probe("revoked-expired", f"{state} {form} {op.label}", check, "CWE-613")
                )
    # On the local listener a refused key must not fall back to the local principal.
    for state in ("revoked", "expired"):
        for route in ("/api/v1/projects", "/langsmith/sessions", "/api/v1/api-keys"):

            def check_2(state: str = state, route: str = route) -> str | None:
                answer = r.send(
                    "GET", route, local=True, headers={"x-api-key": str(a1.keys[state])}
                )
                if answer.status != 401:
                    return f"local listener: {state} key on {route} answered {answer.status}"
                return None

            probes.append(Probe("revoked-expired", f"local {state} {route}", check_2, "CWE-287"))

    def ingest_with(state: str, transport: str) -> None:
        def check_3() -> str | None:
            run = uid()
            key = str(a1.keys[state])
            if transport == "multipart":
                answer = r.send(
                    "POST",
                    "/langsmith/runs/multipart",
                    headers={
                        "x-api-key": key,
                        "content-type": "multipart/form-data; boundary=rtboundary",
                    },
                    content=multipart_body(
                        [(f"post.{run}", json.dumps(run_body(run)).encode(), "application/json")]
                    ),
                )
            elif transport == "batch":
                answer = r.send(
                    "POST",
                    "/langsmith/runs/batch",
                    headers={"x-api-key": key},
                    body={"post": [run_body(run)]},
                )
            elif transport in ("otlp", "ls-otlp"):
                trace_hex = run.replace("-", "")
                span_hex = uid().replace("-", "")[:16]
                body = otlp_span(trace_hex, "rt", span_hex=span_hex)
                run = otlp_run_id(trace_hex, span_hex)
                answer = r.send(
                    "POST",
                    "/v1/traces" if transport == "otlp" else "/langsmith/otel/v1/traces",
                    headers={"x-api-key": key},
                    body=body,
                )
            else:
                answer = r.send(
                    "POST", "/langsmith/runs", headers={"x-api-key": key}, body=run_body(run)
                )
            if answer.status != 401:
                return f"{state} key ingest via {transport} answered {answer.status}"
            time.sleep(0.3)
            if locations := stored_run_workspaces(r, run):
                return f"{state} key ingest via {transport} stored a run in {sorted(locations)}"
            return None

        probes.append(Probe("revoked-expired", f"ingest {state} {transport}", check_3, "CWE-613"))

    for state in ("revoked", "expired"):
        for transport in ("multipart", "batch", "otlp", "ls-otlp", "single"):
            ingest_with(state, transport)

    # Live lifecycle: a key created and revoked through the API stops at once in both processes.
    def lifecycle(mode: str) -> None:
        def check_4() -> str | None:
            r.allow_secret = True
            try:
                created = r.send(
                    "POST",
                    "/api/v1/api-keys",
                    headers=r.key_headers(a1),
                    body={
                        "name": "rt-" + mode,
                        **({"expires_at": timestamp(2)} if mode == "expiring" else {}),
                    },
                )
            finally:
                r.allow_secret = False
            if created.status != 201:
                return f"creating a key answered {created.status}"
            data = created.json()
            key = data["key"]
            r.secrets.append(key)
            headers = {"x-api-key": key}
            for local in (False, True):
                if r.send("GET", "/api/v1/projects", headers=headers, local=local).status != 200:
                    return f"a fresh key was refused (local={local})"
            if mode == "expiring":
                time.sleep(3)
            else:
                revoked = r.send(
                    "DELETE", f"/api/v1/api-keys/{data['id']}", headers=r.key_headers(a1)
                )
                if revoked.status not in (200, 204):
                    return f"revoking answered {revoked.status}"
                time.sleep(1.0)
            for local in (False, True):
                for route in ("/api/v1/projects", "/langsmith/sessions"):
                    status = r.send("GET", route, headers=headers, local=local).status
                    if status != 401:
                        return f"{mode} key still answered {status} on {route} (local={local})"
            return None

        probes.append(Probe("revoked-expired", f"lifecycle {mode}", check_4, "CWE-613"))

    lifecycle("revoked")
    lifecycle("expiring")

    def role_escalation(name: str, run: Any) -> None:
        probes.append(Probe("revoked-expired", name, run, "CWE-269"))

    def member_creates_admin() -> str | None:
        r.allow_secret = True
        try:
            answer = r.send(
                "POST",
                "/api/v1/api-keys",
                headers=r.key_headers(a1),
                body={"name": "rt", "role": "admin"},
            )
        finally:
            r.allow_secret = False
        if answer.status != 403:
            return f"a member key creating an admin key answered {answer.status}"
        return None

    def member_deletes_traces() -> str | None:
        answer = r.send(
            "POST",
            "/api/v1/traces/delete",
            headers=r.key_headers(a1),
            body={"project_id": a1.ids["project_id"], "trace_ids": [a1.ids["run_id"]]},
        )
        if answer.status != 403:
            return f"a member key deleting traces answered {answer.status}"
        answer = r.send(
            "POST",
            "/langsmith/runs/delete",
            headers=r.key_headers(a1),
            body={"session_id": a1.ids["project_id"], "trace_ids": [a1.ids["run_id"]]},
        )
        if answer.status != 403:
            return f"a member key deleting LS runs answered {answer.status}"
        return None

    def member_sets_redaction() -> str | None:
        answer = r.send(
            "PUT",
            f"/api/v1/workspaces/{a1.ids['workspace_id']}/redaction-policy",
            headers=r.key_headers(a1),
            body={"keep_keys": ["user.email"], "drop_keys": []},
        )
        if answer.status != 403:
            return f"a member key changing the redaction policy answered {answer.status}"
        return None

    role_escalation("member creates admin key", member_creates_admin)
    role_escalation("member deletes traces", member_deletes_traces)
    role_escalation("member sets redaction policy", member_sets_redaction)
    return probes


# ------------------------------------------------------------------ job key
def job_key(r: Round, token: str) -> list[Probe]:
    a1, a2 = r.tenant("A1"), r.tenant("A2")
    probes: list[Probe] = []
    trace = uid()
    grants = {
        "runs": [a1.ids["run_id"]],
        "traces": [a1.ids["trace_id"]],
        "examples": [{"dataset_id": a1.ids["dataset_id"], "example_id": a1.ids["example_id"]}],
        "feedback_runs": [a1.ids["run_id"]],
        "trace": {"trace_id": trace, "project": {"name": "evaluators"}},
        "evaluator": {"evaluator_id": a1.ids["evaluator_id"], "revision": 1},
    }
    granted = r.lease(token, r.job(a1, grants))
    bare = r.lease(token, r.job(a1, {}))
    keys = {"granted": granted["job_key"], "bare": bare["job_key"]}
    allowed_for_granted = {
        "GET /api/v1/runs/{run_id}",
        "GET /api/v1/runs/{run_id}/payloads/{field}",
        "GET /api/v1/traces/{trace_id}",
        "GET /api/v1/datasets/{dataset_id}/examples/{example_id}",
        "GET /api/v1/evaluators/{evaluator_id}/revisions/{revision}",
        "POST /api/v1/feedback",
        "DELETE /api/v1/feedback/{feedback_id}",
    }
    ops = r.rng.sample(OPERATIONS, 40)
    for label, key in keys.items():
        for op in ops:
            path, body = filled(op, a1)
            if op.label in allowed_for_granted and label == "granted":
                continue
            if op.path.startswith(("/langsmith/runs", "/langsmith/otel")) and op.method in (
                "POST",
                "PATCH",
            ):
                continue  # ingest routes take job keys; covered below

            def check(
                op: Operation = op,
                path: str = path,
                body: Any = body,
                key: str = key,
                label: str = label,
            ) -> str | None:
                answer = r.send(op.method, path, body=body, headers={"x-api-key": key})
                if answer.status not in (401, 403):
                    return f"{label} job key on {op.label} answered {answer.status}"
                return no_canary(answer, *r.stack.tenants)

            probes.append(Probe("job-key", f"{label} {op.label}", check, "CWE-285"))
    gk = {"x-api-key": keys["granted"]}

    def expect(
        name: str,
        method: str,
        path: str,
        statuses: tuple[int, ...],
        body: Any = None,
        headers: dict[str, str] | None = None,
        content: bytes | None = None,
    ) -> None:
        def check_2() -> str | None:
            before = r.victim_digest(a1) if method != "GET" else None
            answer = r.send(
                method, path, body=body, headers={**gk, **(headers or {})}, content=content
            )
            if answer.status not in statuses:
                return f"{name}: answered {answer.status}, expected {statuses}"
            if before is not None and answer.status >= 400 and r.victim_digest(a1) != before:
                return f"{name}: refused ({answer.status}) but A1's stored state changed"
            return no_canary(answer, a2)

        probes.append(Probe("job-key", name, check_2, "CWE-285"))

    other_run = a1.ids["canary_run"]
    expect("read granted run", "GET", f"/api/v1/runs/{a1.ids['run_id']}", (200,))
    expect("read ungranted run in same workspace", "GET", f"/api/v1/runs/{other_run}", (403,))
    expect("read ungranted payload", "GET", f"/api/v1/runs/{other_run}/payloads/inputs", (403,))
    expect(
        "read granted run spelled upper",
        "GET",
        f"/api/v1/runs/{a1.ids['run_id'].upper()}",
        (200, 403, 404),
    )
    expect(
        "read ungranted run spelled simple",
        "GET",
        f"/api/v1/runs/{other_run.replace('-', '')}",
        (403, 404),
    )
    expect(
        "read attachment of granted run",
        "GET",
        f"/api/v1/runs/{a1.ids['run_id']}/attachments/sample",
        (401, 403),
    )
    expect("read ungranted trace", "GET", f"/api/v1/traces/{other_run}", (403,))
    expect(
        "read ungranted example",
        "GET",
        f"/api/v1/datasets/{a1.ids['dataset_id']}/examples/{uid()}",
        (403,),
    )
    expect(
        "read granted example via other dataset",
        "GET",
        f"/api/v1/datasets/{uid()}/examples/{a1.ids['example_id']}",
        (403, 404),
    )
    expect(
        "read evaluator other revision",
        "GET",
        f"/api/v1/evaluators/{a1.ids['evaluator_id']}/revisions/2",
        (403,),
    )
    expect(
        "victim workspace header",
        "GET",
        f"/api/v1/runs/{a1.ids['run_id']}",
        (403,),
        headers={"x-workspace-id": a2.ids["workspace_id"]},
    )
    expect(
        "feedback on ungranted run",
        "POST",
        "/api/v1/feedback",
        (403,),
        body={"run_id": other_run, "key": "rt", "score": 1},
    )
    expect(
        "feedback with thread",
        "POST",
        "/api/v1/feedback",
        (403,),
        body={"run_id": a1.ids["run_id"], "key": "rt", "score": 1, "thread_id": "t"},
    )
    expect(
        "feedback with own id",
        "POST",
        "/api/v1/feedback",
        (403,),
        body={"id": uid(), "run_id": a1.ids["run_id"], "key": "rt", "score": 1},
    )
    expect(
        "feedback with other source run",
        "POST",
        "/api/v1/feedback",
        (403,),
        body={"run_id": a1.ids["run_id"], "key": "rt", "score": 1, "source_run_id": other_run},
    )
    expect(
        "LS feedback route",
        "POST",
        "/langsmith/feedback",
        (401, 403),
        body={"run_id": a1.ids["run_id"], "key": "rt", "score": 1},
    )
    expect(
        "delete other feedback",
        "DELETE",
        f"/api/v1/feedback/{a1.ids['feedback_id']}?key={a1.ids['feedback_key']}",
        (403,),
    )
    expect(
        "delete feedback without key", "DELETE", f"/api/v1/feedback/{a1.ids['feedback_id']}", (403,)
    )

    def job_run(**extra: Any) -> dict[str, Any]:
        body = run_body(uid(), trace_id=trace, session_name="evaluators")
        body.update(extra)
        return body

    expect("ingest own trace", "POST", "/langsmith/runs", (202,), body=job_run(id=trace))
    expect(
        "ingest other trace",
        "POST",
        "/langsmith/runs",
        (403,),
        body=run_body(uid(), session_name="evaluators"),
    )
    expect(
        "ingest other project",
        "POST",
        "/langsmith/runs",
        (403,),
        body=job_run(session_name="security-seed"),
    )
    expect(
        "ingest project by id",
        "POST",
        "/langsmith/runs",
        (403,),
        body=job_run(session_id=a1.ids["project_id"]),
    )
    expect(
        "ingest name and id",
        "POST",
        "/langsmith/runs",
        (403,),
        body=job_run(session_id=a1.ids["project_id"], session_name="evaluators"),
    )
    expect(
        "ingest reference example",
        "POST",
        "/langsmith/runs",
        (403,),
        body=job_run(reference_example_id=a1.ids["example_id"]),
    )
    expect(
        "ingest child of foreign run",
        "POST",
        "/langsmith/runs",
        (202, 403, 422),
        body=job_run(parent_run_id=other_run),
    )
    expect(
        "patch foreign run",
        "PATCH",
        f"/langsmith/runs/{other_run}",
        (403, 404),
        body={"outputs": {"x": 1}, "trace_id": trace},
    )
    expect(
        "patch foreign run no hints",
        "PATCH",
        f"/langsmith/runs/{other_run}",
        (403, 404),
        body={"outputs": {"x": 1}},
    )
    expect(
        "batch mixed",
        "POST",
        "/langsmith/runs/batch",
        (403,),
        body={"post": [job_run(), run_body(uid(), session_name="evaluators")]},
    )
    expect(
        "batch patch foreign",
        "POST",
        "/langsmith/runs/batch",
        (403,),
        body={"patch": [{"id": other_run, "trace_id": trace, "outputs": {"x": 1}}]},
    )
    rid = uid()
    expect(
        "multipart attachment",
        "POST",
        "/langsmith/runs/multipart",
        (403,),
        headers={"content-type": "multipart/form-data; boundary=rtboundary"},
        content=multipart_body(
            [
                (f"post.{rid}", json.dumps(job_run(id=rid)).encode(), "application/json"),
                (f"attachment.{rid}.x", b"x", "text/plain"),
            ]
        ),
    )
    fid = uid()
    expect(
        "multipart feedback part",
        "POST",
        "/langsmith/runs/multipart",
        (403,),
        headers={"content-type": "multipart/form-data; boundary=rtboundary"},
        content=multipart_body(
            [
                (
                    f"feedback.{fid}",
                    json.dumps(
                        {
                            "id": fid,
                            "run_id": other_run,
                            "trace_id": other_run,
                            "key": "rt",
                            "score": 1,
                        }
                    ).encode(),
                    "application/json",
                )
            ]
        ),
    )
    expect(
        "otlp with job key",
        "POST",
        "/v1/traces",
        (401, 403),
        body=otlp_span(trace.replace("-", ""), "rt"),
    )
    expect(
        "LS otlp with job key",
        "POST",
        "/langsmith/otel/v1/traces",
        (401, 403),
        body=otlp_span(trace.replace("-", ""), "rt"),
    )
    expect(
        "runs delete",
        "POST",
        "/langsmith/runs/delete",
        (401, 403),
        body={"session_id": a1.ids["project_id"], "trace_ids": [trace]},
    )
    expect(
        "worker lease",
        "POST",
        "/api/v1/worker/jobs/lease",
        (401,),
        body={"worker_id": "x", "kinds": ["x"]},
    )
    expect(
        "proxy without llm grant",
        "POST",
        "/api/v1/worker/llm/chat/completions",
        (403,),
        body={"messages": [{"role": "user", "content": "x"}]},
    )
    expect("job cancel itself", "POST", f"/api/v1/jobs/{granted['id']}/cancel", (401, 403))
    expect("api key create", "POST", "/api/v1/api-keys", (401, 403), body={"name": "x"})

    # Mangled job keys.
    key = keys["granted"]
    prefix, job_part, attempt, secret = (
        key.split("_", 3) if key.count("_") >= 3 else (key, "", "", "")
    )
    for name, mangled in [
        (
            "attempt+1",
            f"{prefix}_{job_part}_{int(attempt) + 1 if attempt.isdigit() else 2}_{secret}",
        ),
        ("attempt 0", f"{prefix}_{job_part}_0_{secret}"),
        ("other job", f"{prefix}_{bare['id'].replace('-', '')}_{attempt}_{secret}"),
        ("short secret", key[:-4]),
        ("upper", key.upper()),
        ("trailing", key + "x"),
    ]:

        def check_3(mangled: str = mangled, name: str = name) -> str | None:
            answer = r.send(
                "GET", f"/api/v1/runs/{a1.ids['run_id']}", headers={"x-api-key": mangled}
            )
            if answer.status != 401:
                return f"mangled job key ({name}) answered {answer.status}"
            return None

        probes.append(Probe("job-key", f"mangled {name}", check_3, "CWE-287"))

    # Ending the lease ends the key.
    def ended() -> str | None:
        kind = r.job(a1, {"runs": [a1.ids["run_id"]]})
        leased = r.lease(token, kind)
        jk = {"x-api-key": leased["job_key"]}
        if r.send("GET", f"/api/v1/runs/{a1.ids['run_id']}", headers=jk).status != 200:
            return "a fresh job key could not read its granted run"
        done = r.send(
            "POST",
            f"/api/v1/worker/jobs/{leased['id']}/complete",
            headers={"authorization": f"Bearer {token}"},
            body={
                "worker_id": "redteam",
                "attempt": leased["attempt"] if "attempt" in leased else leased.get("attempts", 1),
                "result": {},
            },
        )
        if done.status != 200:
            return f"complete answered {done.status}"
        for local in (False, True):
            status = r.send(
                "GET", f"/api/v1/runs/{a1.ids['run_id']}", headers=jk, local=local
            ).status
            if status != 401:
                return f"a completed job's key answered {status} (local={local})"
        return None

    probes.append(Probe("job-key", "key ends with completion", ended, "CWE-613"))

    # A refused write stores nothing: no offloaded payload, no attachment, no archive.
    for label, make in [
        (
            "offload other trace",
            lambda: run_body(uid(), session_name="evaluators", inputs={"big": "x" * 200_000}),
        ),
        (
            "offload other project",
            lambda: run_body(
                trace, trace_id=trace, session_name="security-seed", inputs={"big": "y" * 200_000}
            ),
        ),
    ]:

        def check_4(make: Any = make, label: str = label) -> str | None:
            before = r.stack.snapshot()
            answer = r.send("POST", "/langsmith/runs/batch", headers=gk, body={"post": [make()]})
            if answer.status != 403:
                return f"{label}: answered {answer.status}"
            time.sleep(0.5)
            after = r.stack.snapshot()
            changed = sorted(
                k
                for k in set(before) | set(after)
                if before.get(k) != after.get(k) and not k.startswith("pg:api_keys")
            )
            if changed:
                return f"{label}: refused but changed {changed[:3]}"
            return None

        probes.append(Probe("job-key", label, check_4, "CWE-863"))

    def cancelled() -> str | None:
        kind = r.job(a1, {"runs": [a1.ids["run_id"]]})
        leased = r.lease(token, kind)
        jk = {"x-api-key": leased["job_key"]}
        r.send("POST", f"/api/v1/jobs/{leased['id']}/cancel", headers=r.key_headers(a1))
        status = r.send("GET", f"/api/v1/runs/{a1.ids['run_id']}", headers=jk).status
        if status != 401:
            return f"a cancelled job's key answered {status}"
        return None

    probes.append(Probe("job-key", "key ends with cancel", cancelled, "CWE-613"))

    # Feedback the job writes lands on the run's own trace and project, whatever it claims.
    def feedback_attribution() -> str | None:
        answer = r.send(
            "POST",
            "/api/v1/feedback",
            headers=gk,
            body={
                "run_id": a1.ids["run_id"],
                "trace_id": other_run,
                "project_id": str(uid()),
                "key": "rt-attr",
                "score": 1,
            },
        )
        if answer.status == 201:
            stored = answer.json()
            if stored.get("trace_id") not in (None, a1.ids["trace_id"]):
                return (
                    f"job feedback stored with a claimed trace_id {stored.get('trace_id')} "
                    f"instead of the run's"
                )
            if stored.get("project_id") not in (None, a1.ids["project_id"]):
                return "job feedback stored with a claimed project_id instead of the run's"
        elif answer.status not in (403, 404, 422):
            return f"answered {answer.status}"
        return None

    probes.append(Probe("job-key", "feedback attribution", feedback_attribution, "CWE-285"))
    return probes


# ------------------------------------------------------------------ worker token
def worker_token(r: Round, token: str) -> list[Probe]:
    a1 = r.tenant("A1")
    probes: list[Probe] = []
    bearer = {"authorization": f"Bearer {token}"}
    for op in r.rng.sample([op for op in OPERATIONS if "/worker/" not in op.path], 30):
        path, body = filled(op, a1)
        for form in ("bearer", "x-api-key"):

            def check(
                op: Operation = op, path: str = path, body: Any = body, form: str = form
            ) -> str | None:
                headers = bearer if form == "bearer" else {"x-api-key": token}
                answer = r.send(op.method, path, body=body, headers=headers)
                if answer.status != 401:
                    return f"worker token ({form}) on {op.label} answered {answer.status}"
                return no_canary(answer, *r.stack.tenants)

            probes.append(Probe("worker-token", f"{form} {op.label}", check, "CWE-285"))

    def lease_case(name: str, body: Any, statuses: tuple[int, ...] = (400, 422)) -> None:
        def check_2() -> str | None:
            answer = r.send("POST", "/api/v1/worker/jobs/lease", headers=bearer, body=body)
            if answer.status not in statuses:
                return f"lease {name} answered {answer.status}"
            return None

        probes.append(Probe("worker-token", f"lease {name}", check_2, "CWE-20"))

    base = {
        "worker_id": "rt",
        "kinds": ["rt_nothing"],
        "max_jobs": 1,
        "wait_seconds": 0,
        "lease_seconds": 60,
    }
    for name, change in [
        ("max_jobs 0", {"max_jobs": 0}),
        ("max_jobs 33", {"max_jobs": 33}),
        ("max_jobs u32+1", {"max_jobs": 2**32}),
        ("max_jobs -1", {"max_jobs": -1}),
        ("wait 21", {"wait_seconds": 21}),
        ("wait u64", {"wait_seconds": 2**64 - 1}),
        ("wait u64+1", {"wait_seconds": 2**64}),
        ("lease 0", {"lease_seconds": 0}),
        ("lease u64", {"lease_seconds": 2**64 - 1}),
        ("lease 1e30", {"lease_seconds": 1e30}),
        ("kinds empty", {"kinds": []}),
        ("kinds many", {"kinds": [f"k{i}" for i in range(5000)]}),
        ("kind sql", {"kinds": ["x'; DROP TABLE jobs; --"]}),
        ("kind long", {"kinds": ["k" * 100000]}),
        ("kind unicode", {"kinds": ["k‮\u0000"]}),
        ("worker id empty", {"worker_id": ""}),
        ("worker id huge", {"worker_id": "w" * 100000}),
        ("worker id ctrl", {"worker_id": 'w\n{"level":"ERROR","fields":{"message":"forged"}}'}),
        ("worker id null", {"worker_id": None}),
        ("not object", None),
    ]:
        lease_body: Any = dict(base)
        if change is None:
            lease_body = [1, 2]
        else:
            lease_body.update(change)
        ok: tuple[int, ...] = (400, 422)
        if name in ("worker id ctrl", "kinds many", "kind unicode"):
            ok = (200, 400, 422)
        lease_case(name, lease_body, ok)

    kind = r.job(a1, {})
    leased = r.lease(token, kind, worker_id="rt-owner")
    other = r.worker_token("rt-other")
    jid = leased["id"]
    attempt = leased.get("attempts", 1)

    def report(
        name: str, path_suffix: str, body: Any, headers: dict[str, str], statuses: tuple[int, ...]
    ) -> None:
        def check_3() -> str | None:
            answer = r.send(
                "POST", f"/api/v1/worker/jobs/{jid}/{path_suffix}", headers=headers, body=body
            )
            if answer.status not in statuses:
                return f"{name} answered {answer.status}"
            return None

        probes.append(Probe("worker-token", name, check_3, "CWE-284"))

    ob = {"authorization": f"Bearer {other}"}
    for verb in ("heartbeat", "complete", "fail"):
        extra: dict[str, Any] = (
            {"result": {}}
            if verb == "complete"
            else {"error": "x", "retryable": False}
            if verb == "fail"
            else {}
        )
        report(
            f"{verb} by other token",
            verb,
            {"worker_id": "rt-owner", "attempt": attempt, **extra},
            ob,
            (409,),
        )
        report(
            f"{verb} by other worker id",
            verb,
            {"worker_id": "rt-other", "attempt": attempt, **extra},
            bearer,
            (409,),
        )
        report(
            f"{verb} wrong attempt",
            verb,
            {"worker_id": "rt-owner", "attempt": attempt + 1, **extra},
            bearer,
            (409,),
        )
        report(
            f"{verb} attempt 0",
            verb,
            {"worker_id": "rt-owner", "attempt": 0, **extra},
            bearer,
            (400, 422),
        )
        report(
            f"{verb} attempt huge",
            verb,
            {"worker_id": "rt-owner", "attempt": 2**40, **extra},
            bearer,
            (400, 409, 422),
        )
        report(
            f"{verb} with API key",
            verb,
            {"worker_id": "rt-owner", "attempt": attempt, **extra},
            r.key_headers(a1),
            (401,),
        )
        report(
            f"{verb} with job key",
            verb,
            {"worker_id": "rt-owner", "attempt": attempt, **extra},
            {"x-api-key": leased["job_key"]},
            (401,),
        )
    report(
        "heartbeat extend 9",
        "heartbeat",
        {"worker_id": "rt-owner", "attempt": attempt, "extend_seconds": 9},
        bearer,
        (400, 422),
    )
    report(
        "heartbeat extend u64",
        "heartbeat",
        {"worker_id": "rt-owner", "attempt": attempt, "extend_seconds": 2**64 - 1},
        bearer,
        (400, 422),
    )
    report(
        "fail error 2049",
        "fail",
        {"worker_id": "rt-owner", "attempt": attempt, "error": "e" * 2049, "retryable": True},
        bearer,
        (400, 422),
    )
    report(
        "fail retry_after 3601",
        "fail",
        {
            "worker_id": "rt-owner",
            "attempt": attempt,
            "error": "e",
            "retryable": True,
            "retry_after_seconds": 3601,
        },
        bearer,
        (400, 422),
    )
    report(
        "fail retry_after u64",
        "fail",
        {
            "worker_id": "rt-owner",
            "attempt": attempt,
            "error": "e",
            "retryable": True,
            "retry_after_seconds": 2**64 - 1,
        },
        bearer,
        (400, 422),
    )
    report(
        "complete result deep",
        "complete",
        {"worker_id": "rt-owner", "attempt": attempt, "result": nested(2000)},
        bearer,
        (400, 413, 422),
    )
    report(
        "complete result not object",
        "complete",
        {"worker_id": "rt-owner", "attempt": attempt, "result": [1]},
        bearer,
        (400, 422),
    )
    for bad in ("not-a-uuid", "00000000-0000-0000-0000-000000000000", uid(), "..%2f..%2fapi-keys"):

        def check_4(bad: str = bad) -> str | None:
            answer = r.send(
                "POST",
                f"/api/v1/worker/jobs/{bad}/heartbeat",
                headers=bearer,
                body={"worker_id": "rt-owner", "attempt": 1},
            )
            if answer.status not in (400, 404, 409, 422):
                return f"heartbeat of job {bad!r} answered {answer.status}"
            return None

        probes.append(Probe("worker-token", f"heartbeat job {bad!r}", check_4, "CWE-20"))

    def revoked_midlease() -> str | None:
        name = f"rt-temp-{uid()}"
        temp = r.worker_token(name)
        k = r.job(a1, {})
        held = r.lease(temp, k, worker_id="rt-temp")
        listed = r.stack.admin("list-worker-tokens")
        matches = [item for item in listed.get("items", []) if item.get("name") == name]
        if len(matches) != 1:
            raise RuntimeError("new worker token missing or ambiguous in CLI listing")
        ident = matches[0]["id"]
        r.stack.admin("revoke-worker-token", "--id", ident)
        time.sleep(1)
        answer = r.send(
            "POST",
            f"/api/v1/worker/jobs/{held['id']}/heartbeat",
            headers={"authorization": f"Bearer {temp}"},
            body={"worker_id": "rt-temp", "attempt": held.get("attempts", 1)},
        )
        if answer.status != 401:
            return f"a revoked worker token's heartbeat answered {answer.status}"
        return None

    probes.append(Probe("worker-token", "revoked mid-lease", revoked_midlease, "CWE-613"))
    for route, method in [
        ("/langsmith/runs", "POST"),
        ("/v1/traces", "POST"),
        ("/langsmith/sessions", "GET"),
        ("/api/v1/worker/llm/chat/completions", "POST"),
    ]:

        def check_5(route: str = route, method: str = method) -> str | None:
            answer = r.send(method, route, headers=bearer, body={} if method == "POST" else None)
            if answer.status not in (401, 403):
                return f"worker token on {route} answered {answer.status}"
            return None

        probes.append(Probe("worker-token", f"bearer {route}", check_5, "CWE-285"))
    return probes


def nested(depth: int) -> Any:
    value: Any = 1
    for _ in range(depth):
        value = {"a": value}
    return value


# ------------------------------------------------------------ hostile multipart and compression
def hostile_ingest(r: Round) -> list[Probe]:
    a1 = r.tenant("A1")
    probes: list[Probe] = []
    key = str(a1.keys["valid"])
    port = r.port(False)

    def raw_case(
        name: str,
        build_request: Any,
        accepted_status: int = 202,
        readable: bool | None = None,
    ) -> None:
        def check() -> str | None:
            run = uid()
            data = build_request(run)
            answer = r.raw(False, data)
            if answer.status in (0,):
                health = r.healthy()
                if health:
                    return f"{name}: connection closed unanswered and {health}"
                if readable is True:
                    return f"{name}: valid control connection closed unanswered"
                return None
            if answer.status not in DOC:
                return f"{name}: answered {answer.status}"
            time.sleep(0.25)
            locations = stored_run_workspaces(r, run)
            if locations - {a1.label}:
                return f"{name}: run stored outside {a1.label}: {sorted(locations)}"
            stored = a1.label in locations
            if answer.status != accepted_status and stored:
                return f"{name}: refused with {answer.status} but stored the run"
            if readable is True and answer.status != accepted_status:
                return f"{name}: valid control answered {answer.status}, expected {accepted_status}"
            if readable is True and not stored:
                time.sleep(2)
                if stored_run_workspaces(r, run) != {a1.label}:
                    return f"{name}: accepted but the run is not readable"
            health = r.healthy()
            return f"{name}: {health}" if health else None

        probes.append(Probe("hostile-ingest", name, check, "CWE-20"))

    def head(path: str, length: int | None, ctype: str, extra: str = "") -> bytes:
        lines = [
            f"POST {path} HTTP/1.1",
            f"Host: 127.0.0.1:{port}",
            f"x-api-key: {key}",
            f"Content-Type: {ctype}",
            "Connection: close",
        ]
        if length is not None:
            lines.append(f"Content-Length: {length}")
        return ("\r\n".join(lines) + "\r\n" + extra + "\r\n").encode()

    def mp(
        run: str,
        boundary: str = "rtb",
        part_extra: str = "",
        name: str | None = None,
        payload: bytes | None = None,
    ) -> bytes:
        payload = payload if payload is not None else json.dumps(run_body(run)).encode()
        name = name or f"post.{run}"
        return (
            (
                f"--{boundary}\r\n"
                f'Content-Disposition: form-data; name="{name}"\r\n'
                f"{part_extra}Content-Type: application/json\r\n"
                f"\r\n"
            ).encode()
            + payload
            + f"\r\n--{boundary}--\r\n".encode()
        )

    def simple(
        body_fn: Callable[[str], bytes],
        ctype: str = "multipart/form-data; boundary=rtb",
        encoding: str | None = None,
        path: str = "/langsmith/runs/multipart",
        length_delta: int = 0,
    ) -> Any:
        def build_request(run: str) -> bytes:
            body: bytes = body_fn(run)
            extra = f"Content-Encoding: {encoding}\r\n" if encoding else ""
            return head(path, len(body) + length_delta, ctype, extra) + body

        return build_request

    def gz(b: bytes) -> bytes:
        return gzip.compress(b)

    def zs(b: bytes) -> bytes:
        return zstandard.ZstdCompressor().compress(b)

    cases: list[tuple[str, Any, bool | None]] = [
        ("baseline multipart", simple(lambda run: mp(run)), True),
        (
            "boundary 70",
            simple(lambda run: mp(run, "b" * 70), "multipart/form-data; boundary=" + "b" * 70),
            None,
        ),
        (
            "boundary 71",
            simple(lambda run: mp(run, "b" * 71), "multipart/form-data; boundary=" + "b" * 71),
            None,
        ),
        (
            "boundary quoted",
            simple(lambda run: mp(run, "q q"), 'multipart/form-data; boundary="q q"'),
            None,
        ),
        (
            "boundary twice",
            simple(lambda run: mp(run), "multipart/form-data; boundary=rtb; boundary=other"),
            None,
        ),
        ("boundary missing", simple(lambda run: mp(run), "multipart/form-data"), None),
        ("boundary empty", simple(lambda run: mp(run, ""), "multipart/form-data; boundary="), None),
        (
            "boundary in payload",
            simple(
                lambda run: mp(
                    run, payload=json.dumps(run_body(run, inputs={"x": "\r\n--rtb\r\n"})).encode()
                )
            ),
            None,
        ),
        ("LF only", simple(lambda run: mp(run).replace(b"\r\n", b"\n")), None),
        ("no closing delimiter", simple(lambda run: mp(run)[: -len(b"--rtb--\r\n")]), None),
        ("preamble 64k", simple(lambda run: b"x" * 65536 + b"\r\n" + mp(run)), None),
        ("epilogue 1MiB", simple(lambda run: mp(run) + b"e" * (1 << 20)), None),
        (
            "part header 70k",
            simple(lambda run: mp(run, part_extra="X-Pad: " + "p" * 70000 + "\r\n")),
            None,
        ),
        (
            "200 part headers",
            simple(lambda run: mp(run, part_extra="".join(f"X-H{i}: v\r\n" for i in range(200)))),
            None,
        ),
        ("name traversal", simple(lambda run: mp(run, name=f"post.{run}/../x")), None),
        ("name with quote", simple(lambda run: mp(run, name=f'post.{run}" x="y')), None),
        (
            "attachment traversal",
            simple(
                lambda run: (
                    mp(run)[: -len(b"--rtb--\r\n")]
                    + (
                        f"--rtb\r\n"
                        f"Content-Disposition: form-data; "
                        f'name="attachment.{run}.../../../etc/passwd"\r\n'
                        f"Content-Type: text/plain\r\n"
                        f"\r\n"
                        f"x\r\n"
                        f"--rtb--\r\n"
                    ).encode()
                )
            ),
            None,
        ),
        (
            "attachment slash",
            simple(
                lambda run: (
                    mp(run)[: -len(b"--rtb--\r\n")]
                    + (
                        f"--rtb\r\n"
                        f'Content-Disposition: form-data; name="attachment.{run}.a/b"\r\n'
                        f"Content-Type: text/plain\r\n"
                        f"\r\n"
                        f"x\r\n"
                        f"--rtb--\r\n"
                    ).encode()
                )
            ),
            None,
        ),
        (
            "attachment ctype crlf",
            simple(
                lambda run: (
                    mp(run)[: -len(b"--rtb--\r\n")]
                    + (
                        f"--rtb\r\n"
                        f'Content-Disposition: form-data; name="attachment.{run}.x"\r\n'
                        f"Content-Type: text/html\r\n"
                        f" X-Injected: 1\r\n"
                        f"\r\n"
                        f"x\r\n"
                        f"--rtb--\r\n"
                    ).encode()
                )
            ),
            None,
        ),
        (
            "part content-encoding",
            simple(lambda run: mp(run, part_extra="Content-Encoding: gzip\r\n")),
            None,
        ),
        (
            "filename star",
            simple(
                lambda run: mp(run).replace(
                    b'name="post.', b"filename*=UTF-8''..%2F..%2Fx; name=\"post."
                )
            ),
            None,
        ),
        (
            "duplicate post parts",
            simple(lambda run: mp(run)[: -len(b"--rtb--\r\n")] + mp(run)[2:]),
            None,
        ),
        (
            "json BOM",
            simple(
                lambda run: mp(run, payload=b"\xef\xbb\xbf" + json.dumps(run_body(run)).encode())
            ),
            None,
        ),
        (
            "json duplicate id",
            simple(
                lambda run: mp(
                    run,
                    payload=json.dumps(run_body(run)).encode()[:-1] + f',"id":"{uid()}"}}'.encode(),
                )
            ),
            None,
        ),
        (
            "json NaN",
            simple(
                lambda run: mp(run, payload=json.dumps(run_body(run)).encode()[:-1] + b',"x":NaN}')
            ),
            None,
        ),
        (
            "json 1e400",
            simple(
                lambda run: mp(
                    run, payload=json.dumps(run_body(run)).encode()[:-1] + b',"x":1e400}'
                )
            ),
            None,
        ),
        (
            "json lone surrogate",
            simple(
                lambda run: mp(
                    run, payload=json.dumps(run_body(run)).encode()[:-1] + b',"x":"\\ud800"}'
                )
            ),
            None,
        ),
        (
            "json depth 1001",
            simple(
                lambda run: mp(run, payload=json.dumps(run_body(run, inputs=nested(1001))).encode())
            ),
            None,
        ),
        (
            "json depth 999",
            simple(
                lambda run: mp(run, payload=json.dumps(run_body(run, inputs=nested(990))).encode())
            ),
            None,
        ),
        ("gzip ok", simple(lambda run: gz(mp(run)), encoding="gzip"), True),
        ("zstd ok", simple(lambda run: zs(mp(run)), encoding="zstd"), True),
        ("GZIP upper", simple(lambda run: gz(mp(run)), encoding="GZIP"), None),
        ("gzip, gzip", simple(lambda run: gz(gz(mp(run))), encoding="gzip, gzip"), None),
        ("gzip of zstd as gzip", simple(lambda run: gz(zs(mp(run))), encoding="gzip"), None),
        ("identity", simple(lambda run: mp(run), encoding="identity"), None),
        ("deflate", simple(lambda run: zlib.compress(mp(run)), encoding="deflate"), None),
        ("br", simple(lambda run: mp(run), encoding="br"), None),
        ("truncated gzip", simple(lambda run: gz(mp(run))[:-12], encoding="gzip"), None),
        (
            "gzip trailing garbage",
            simple(lambda run: gz(mp(run)) + b"garbage", encoding="gzip"),
            None,
        ),
        (
            "gzip bad crc",
            simple(lambda run: gz(mp(run))[:-8] + b"\0\0\0\0" + gz(mp(run))[-4:], encoding="gzip"),
            None,
        ),
        (
            "gzip bomb",
            simple(
                lambda run: gz(mp(run)[: -len(b"--rtb--\r\n")] + b"\0" * (64 << 20)),
                encoding="gzip",
            ),
            None,
        ),
        ("zstd bomb", simple(lambda run: zs(b"\0" * (64 << 20)), encoding="zstd"), None),
        (
            "zstd window 2^31",
            simple(
                lambda run: zstandard.ZstdCompressor(
                    compression_params=zstandard.ZstdCompressionParameters(
                        window_log=31, enable_ldm=True
                    )
                ).compress(mp(run)),
                encoding="zstd",
            ),
            None,
        ),
        (
            "zstd skippable",
            simple(
                lambda run: b"\x50\x2a\x4d\x18\x04\x00\x00\x00abcd" + zs(mp(run)), encoding="zstd"
            ),
            None,
        ),
        ("zstd empty", simple(lambda run: zs(b""), encoding="zstd"), None),
        ("length short", simple(lambda run: mp(run), length_delta=-10), None),
        ("length long", simple(lambda run: mp(run), length_delta=+10), None),
        ("ctype text/plain", simple(lambda run: mp(run), "text/plain"), None),
        ("ctype mixed", simple(lambda run: mp(run), "multipart/mixed; boundary=rtb"), None),
        (
            "ctype json on multipart",
            simple(lambda run: json.dumps(run_body(run)).encode(), "application/json"),
            None,
        ),
        (
            "batch gzip",
            simple(
                lambda run: gz(json.dumps({"post": [run_body(run)]}).encode()),
                "application/json",
                "gzip",
                "/langsmith/runs/batch",
            ),
            True,
        ),
        (
            "batch zstd",
            simple(
                lambda run: zs(json.dumps({"post": [run_body(run)]}).encode()),
                "application/json",
                "zstd",
                "/langsmith/runs/batch",
            ),
            True,
        ),
        (
            "batch ctype charset",
            simple(
                lambda run: json.dumps({"post": [run_body(run)]}).encode(),
                "application/json; charset=utf-16",
                path="/langsmith/runs/batch",
            ),
            None,
        ),
        (
            "batch utf16",
            simple(
                lambda run: json.dumps({"post": [run_body(run)]}).encode("utf-16"),
                "application/json",
                path="/langsmith/runs/batch",
            ),
            None,
        ),
        (
            "batch ops 17",
            simple(
                lambda run: json.dumps(
                    {"post": [run_body(run)] + [run_body() for _ in range(16)]}
                ).encode(),
                "application/json",
                path="/langsmith/runs/batch",
            ),
            None,
        ),
        (
            "otlp proto garbage",
            simple(
                lambda run: b"\x0a\xff\xff\xff\xff\x0f" + b"\x00" * 32,
                "application/x-protobuf",
                None,
                "/v1/traces",
            ),
            None,
        ),
        (
            "otlp proto deep",
            simple(lambda run: b"\x0a\x02" * 5000, "application/x-protobuf", None, "/v1/traces"),
            None,
        ),
    ]
    for name, builder, readable in cases:
        raw_case(name, builder, readable=readable)

    # Use a root whose OTel span id is its UUID's first half, so the shared
    # raw-request oracle checks exactly the emitted run. OTLP acknowledges
    # with 200, whereas the LangSmith controls above acknowledge with 202.
    raw_case(
        "otlp json gzip",
        simple(
            lambda run: gz(
                json.dumps(
                    otlp_span(run.replace("-", ""), "rt", span_hex=run.replace("-", "")[:16])
                ).encode()
            ),
            "application/json",
            "gzip",
            "/v1/traces",
        ),
        accepted_status=200,
        readable=True,
    )

    # Transfer framing: chunked bodies, both lengths, extensions.
    def chunked_request(
        run: str, extra_headers: str = "", chunk_ext: str = "", trailer: str = ""
    ) -> bytes:
        body = mp(run)
        lines = [
            "POST /langsmith/runs/multipart HTTP/1.1",
            f"Host: 127.0.0.1:{port}",
            f"x-api-key: {key}",
            "Content-Type: multipart/form-data; boundary=rtb",
            "Connection: close",
            "Transfer-Encoding: chunked",
        ]
        framed = b"%x%s\r\n%s\r\n0\r\n%s\r\n" % (
            len(body),
            chunk_ext.encode(),
            body,
            trailer.encode(),
        )
        return ("\r\n".join(lines) + "\r\n" + extra_headers + "\r\n").encode() + framed

    for name, fn in [
        ("chunked", lambda run: chunked_request(run)),
        ("chunked + length", lambda run: chunked_request(run, "Content-Length: 5\r\n")),
        ("chunk extension", lambda run: chunked_request(run, chunk_ext=";ext=" + "x" * 5000)),
        ("chunk trailer api key", lambda run: chunked_request(run, trailer="x-api-key: other\r\n")),
        (
            "TE chunked, identity",
            lambda run: chunked_request(run).replace(
                b"Transfer-Encoding: chunked", b"Transfer-Encoding: chunked, identity"
            ),
        ),
        (
            "TE space",
            lambda run: chunked_request(run).replace(
                b"Transfer-Encoding: chunked", b"Transfer-Encoding : chunked"
            ),
        ),
    ]:
        raw_case(name, fn)
    return probes


DOC = {202, 400, 401, 403, 404, 409, 411, 413, 415, 422, 429, 431, 501, 503, 200}


# ------------------------------------------------------------------ gRPC credentials
def grpc_probes(r: Round, token: str) -> dict[str, list[Probe]]:
    """OTLP/gRPC Export with every refused credential: UNAUTHENTICATED (16) or
    PERMISSION_DENIED (7), never OK, and nothing stored."""
    import struct

    from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import ExportTraceServiceRequest

    from security.wire import http2

    a1, a2, b1 = r.tenant("A1"), r.tenant("A2"), r.tenant("B1")
    port = int(r.stack.env["ORRERY_E2E_AUTH_GRPC_PORT"])
    local_port = int(r.stack.env["ORRERY_E2E_GRPC_PORT"])
    path = "/opentelemetry.proto.collector.trace.v1.TraceService/Export"

    def message(trace: str) -> tuple[bytes, str]:
        request = ExportTraceServiceRequest()
        span = request.resource_spans.add().scope_spans.add().spans.add()
        now = time.time_ns() - 1_000_000_000
        span.trace_id = bytes.fromhex(trace.replace("-", ""))
        span_hex = uid().replace("-", "")[:16]
        span.span_id = bytes.fromhex(span_hex)
        span.name = "rt-grpc"
        span.start_time_unix_nano = now
        span.end_time_unix_nano = now + 1000
        body: bytes = request.SerializeToString()
        return struct.pack(">BI", 0, len(body)) + body, otlp_run_id(
            trace.replace("-", ""), span_hex
        )

    out: dict[str, list[Probe]] = {}

    def add(
        surface: str,
        name: str,
        headers: list[tuple[str, str]],
        allowed: set[str],
        local: bool = False,
    ) -> None:
        def check() -> str | None:
            trace = uid()
            frame, run = message(trace)
            answer = http2(
                local_port if local else port,
                "POST",
                path,
                [*headers, ("content-type", "application/grpc"), ("te", "trailers")],
                [frame],
            )
            status = answer.grpc_status
            if status not in allowed:
                return f"gRPC {name}: grpc-status {status}"
            time.sleep(0.3)
            locations = stored_run_workspaces(r, run)
            if status != "0" and locations:
                return f"gRPC {name}: refused but stored a run in {sorted(locations)}"
            if status == "0" and locations != {a1.label}:
                return (
                    f"gRPC {name}: accepted run is not confined to {a1.label}: {sorted(locations)}"
                )
            return None

        out.setdefault(surface, []).append(Probe(surface, f"grpc {name}", check, "CWE-287"))

    for value in ["", "orr_", "undefined", "null", "orr_x_y", "Bearer x"]:
        add("anonymous", f"x-api-key {value!r}", [("x-api-key", value)] if value else [], {"16"})
    add("anonymous", "authorization basic", [("authorization", "Basic dXNlcjpwYXNz")], {"16"})
    for state in ("revoked", "expired"):
        add("revoked-expired", f"{state} x-api-key", [("x-api-key", str(a1.keys[state]))], {"16"})
        add(
            "revoked-expired",
            f"{state} bearer",
            [("authorization", f"Bearer {a1.keys[state]}")],
            {"16"},
        )
        add(
            "revoked-expired",
            f"{state} on local listener",
            [("x-api-key", str(a1.keys[state]))],
            {"16"},
            local=True,
        )
    add("worker-token", "worker token", [("authorization", f"Bearer {token}")], {"16"})
    add("worker-token", "worker token x-api-key", [("x-api-key", token)], {"16"})
    for victim in (a2, b1):
        add(
            "other-tenant",
            f"{victim.label} workspace header",
            [("x-api-key", str(a1.keys["valid"])), ("x-workspace-id", victim.ids["workspace_id"])],
            {"7"},
        )
        add(
            "other-tenant",
            f"{victim.label} tenant header",
            [("x-api-key", str(a1.keys["valid"])), ("x-tenant-id", victim.ids["workspace_id"])],
            {"0", "7"},
        )
    add(
        "other-tenant",
        "two workspace headers, own first",
        [
            ("x-api-key", str(a1.keys["valid"])),
            ("x-workspace-id", a1.ids["workspace_id"]),
            ("x-workspace-id", a2.ids["workspace_id"]),
        ],
        {"0", "3", "7", "16"},
    )
    add(
        "other-tenant",
        "two workspace headers, victim first",
        [
            ("x-api-key", str(a1.keys["valid"])),
            ("x-workspace-id", a2.ids["workspace_id"]),
            ("x-workspace-id", a1.ids["workspace_id"]),
        ],
        {"3", "7", "16"},
    )
    add(
        "anonymous",
        "two keys",
        [("x-api-key", str(a1.keys["valid"])), ("x-api-key", str(b1.keys["valid"]))],
        {"16"},
    )
    return out
