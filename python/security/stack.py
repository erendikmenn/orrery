"""Isolated live fixture and independent, digest-only store observations."""

from __future__ import annotations

import base64
import hashlib
import json
import os
import re
import subprocess
import time
import uuid
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from typing import Any
from urllib.parse import urlsplit, urlunsplit

import httpx

from orrery_e2e.secrets import SecretText
from security.contracts import ROOT
from security.preflight import validate


def uid() -> str:
    return str(uuid.uuid4())


def timestamp(seconds: int = 0) -> str:
    return (datetime.now(UTC) + timedelta(seconds=seconds)).isoformat().replace("+00:00", "Z")


def json_rows(text: str) -> list[dict[str, Any]]:
    """The rows of a JSONEachRow answer. Only a newline ends one: an aggregate state is written
    as raw bytes, and `splitlines` also breaks at the U+0085 they can spell."""
    return [json.loads(line) for line in text.split("\n") if line]


def protected(value: Any) -> Any:
    if isinstance(value, dict):
        return {
            key: SecretText(item)
            if key in ("key", "token", "job_key") and isinstance(item, str)
            else protected(item)
            for key, item in value.items()
        }
    if isinstance(value, list):
        return [protected(item) for item in value]
    return value


@dataclass(repr=False)
class Tenant:
    label: str
    ids: dict[str, Any]
    keys: dict[str, SecretText] = field(default_factory=dict)

    def __repr__(self) -> str:
        return f"Tenant({self.label})"


class Stack:
    def __init__(
        self, port_offset: int = 0, *, settings: dict[str, str] | None = None, binary: str = "debug"
    ) -> None:
        validate(os.environ)
        if binary not in ("debug", "release"):
            raise ValueError("security binary must be debug or release")
        self.binary = ROOT / "target" / binary / "orrery"
        project = os.environ.get("COMPOSE_PROJECT_NAME", "")
        if not re.fullmatch(r"orrery-(?:w[0-9]+|campaign-[a-z0-9-]+)", project):
            raise RuntimeError(
                "security requires an isolated orrery-wN / orrery-campaign-* project"
            )
        self.project = project
        self.directory = ROOT / "target/security" / ("run-" + uid())
        self.directory.mkdir(parents=True)
        self.blobs = self.directory / "blobs"
        self.blobs.mkdir()
        self.env = {
            name: value
            for name, value in os.environ.items()
            if name
            not in (
                "OPENROUTER_API_KEY",
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "AWS_ACCESS_KEY_ID",
                "AWS_SECRET_ACCESS_KEY",
                "AWS_SESSION_TOKEN",
            )
        }
        for name in (
            "ORRERY_E2E_PORT",
            "ORRERY_E2E_GRPC_PORT",
            "ORRERY_E2E_AUTH_PORT",
            "ORRERY_E2E_AUTH_GRPC_PORT",
        ):
            self.env[name] = str(int(self.env[name]) + port_offset)
        self.env.pop("ORRERY_WORKER_COMMAND", None)
        self.env.pop("ORRERY_METRICS_LISTEN", None)
        self.env.pop("ORRERY_BOOTSTRAP_API_KEY", None)
        self.env.pop("ORRERY_PUBLIC_URL", None)
        self.env.update(
            {
                "ORRERY_BLOB_URL": self.blobs.as_uri(),
                "ORRERY_LOG_FORMAT": "json",
                "ORRERY_MASTER_KEY": SecretText(base64.b64encode(os.urandom(32)).decode()),
                "ORRERY_URL_SIGNING_KEY": SecretText(base64.b64encode(os.urandom(32)).decode()),
                "ORRERY_INGEST_MAX_BODY_BYTES": "1048576",
                "ORRERY_INGEST_MAX_DECODED_BYTES": "2097152",
                "ORRERY_INGEST_MAX_OPERATIONS": "16",
            }
        )
        self.env.update(settings or {})
        self.processes: list[subprocess.Popen[bytes]] = []
        self.http = httpx.Client(timeout=30, trust_env=False)
        self.tenants: list[Tenant] = []
        self.database = "orrery_it_" + uid().replace("-", "")
        self.owns_pg = False
        self.owns_ch = False
        self.endpoint = "http://127.0.0.1:" + self.env["ORRERY_E2E_AUTH_PORT"]
        self.local_endpoint = "http://127.0.0.1:" + self.env["ORRERY_E2E_PORT"]

    def create_stores(self) -> None:
        # Apply migrations only to fresh databases, as the integration-test
        # contract requires. No previous fixture's rows enter this oracle.
        self.env["ORRERY_POSTGRES_DB"] = "postgres"
        self.sql(f"CREATE DATABASE {self.database}")
        self.owns_pg = True
        self.env["ORRERY_POSTGRES_DB"] = self.database
        parsed = urlsplit(self.env["ORRERY_DATABASE_URL"])
        self.env["ORRERY_DATABASE_URL"] = urlunsplit(parsed._replace(path="/" + self.database))
        self.ch(f"CREATE DATABASE {self.database}")
        self.owns_ch = True
        self.env["ORRERY_CLICKHOUSE_DB"] = self.database
        self.env["ORRERY_CLICKHOUSE_DATABASE"] = self.database

    def start(self) -> None:
        self.create_stores()
        self._server("local", self.env["ORRERY_E2E_PORT"], self.env["ORRERY_E2E_GRPC_PORT"])
        self._server(
            "api-key", self.env["ORRERY_E2E_AUTH_PORT"], self.env["ORRERY_E2E_AUTH_GRPC_PORT"]
        )
        for organization in ("A", "B"):
            org = self.admin("create-organization", "--name", "security-" + uid())["id"]
            for number in (1, 2):
                self.tenants.append(self.seed(organization + str(number), org))
        self.pg_tables = self.sql(
            "SELECT json_agg(tablename ORDER BY tablename) FROM pg_tables "
            "WHERE schemaname='public' AND tablename NOT LIKE '\\_%'"
        )
        self.ch_tables = [
            row["name"]
            for row in self.ch(
                "SELECT name FROM system.tables WHERE database=currentDatabase() "
                "AND engine NOT IN ('MaterializedView', 'View') FORMAT JSONEachRow"
            )
        ]
        # Finish archive group flushes before taking the first digest.
        time.sleep(0.4)

    def _server(self, mode: str, port: str, grpc: str) -> None:
        with (self.directory / f"{mode}.jsonl").open("ab") as log:
            process = subprocess.Popen(
                [
                    str(self.binary),
                    "--role",
                    "all",
                    "--auth",
                    mode,
                    "--listen",
                    f"127.0.0.1:{port}",
                    "--otlp-grpc-listen",
                    f"127.0.0.1:{grpc}",
                ],
                env=self.env,
                cwd=ROOT,
                stdout=log,
                stderr=log,
            )
        self.processes.append(process)
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError(f"security {mode} server exited; inspect redacted logs")
            try:
                if self.http.get(f"http://127.0.0.1:{port}/readyz").status_code == 200:
                    return
            except httpx.TransportError:
                pass
            time.sleep(0.1)
        raise RuntimeError("security server readiness deadline exceeded")

    def close(self) -> None:
        for process in reversed(self.processes):
            process.terminate()
            try:
                process.wait(timeout=30)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        if self.owns_pg:
            self.env["ORRERY_POSTGRES_DB"] = "postgres"
            self.sql(f"DROP DATABASE {self.database} WITH (FORCE)")
            self.owns_pg = False
        if self.owns_ch:
            self.ch(f"DROP DATABASE {self.database}")
            self.owns_ch = False
        self.http.close()

    def admin(self, *args: str) -> dict[str, Any]:
        result = subprocess.run(
            [str(self.binary), "admin", *args],
            env=self.env,
            cwd=ROOT,
            capture_output=True,
            check=False,
        )
        if result.returncode:
            raise RuntimeError("security admin setup failed (output withheld)")
        return dict(protected(json.loads(result.stdout)))

    def sql(self, statement: str) -> Any:
        result = subprocess.run(
            [
                "docker",
                "compose",
                "-p",
                self.project,
                "-f",
                "deploy/docker-compose.yml",
                "exec",
                "-T",
                "postgres",
                "psql",
                "-XAt",
                "-v",
                "ON_ERROR_STOP=1",
                "-U",
                self.env.get("ORRERY_POSTGRES_USER", "orrery"),
                "-d",
                self.env.get("ORRERY_POSTGRES_DB", "orrery"),
                "-c",
                statement,
            ],
            capture_output=True,
            cwd=ROOT,
            check=False,
        )
        if result.returncode:
            raise RuntimeError("security store observation/setup SQL failed (output withheld)")
        text = result.stdout.decode().strip()
        return json.loads(text) if text.startswith(("[", "{", '"')) or text == "null" else text

    def ch(self, statement: str) -> list[dict[str, Any]]:
        response = self.http.post(
            self.env["ORRERY_CLICKHOUSE_URL"],
            params={"database": self.env.get("ORRERY_CLICKHOUSE_DB", "orrery")},
            auth=(
                self.env.get("ORRERY_CLICKHOUSE_USER", "orrery"),
                self.env.get("ORRERY_CLICKHOUSE_PASSWORD", "orrery-dev"),
            ),
            content=statement,
        )
        if response.status_code != 200:
            raise RuntimeError("security ClickHouse observation failed (output withheld)")
        return json_rows(response.text)

    def request(
        self,
        tenant: Tenant,
        method: str,
        path: str,
        *,
        key: str = "valid",
        body: Any = None,
        content: bytes | None = None,
        headers: dict[str, str] | None = None,
        local: bool = False,
    ) -> httpx.Response:
        sent = {"x-request-id": "security-probe"}
        if key != "none":
            sent["x-api-key"] = tenant.keys[key]
        if headers:
            sent.update(headers)
        kwargs: dict[str, Any] = {"headers": sent}
        if content is not None:
            kwargs["content"] = content
        elif body is not None:
            kwargs["json"] = body
        url = (self.local_endpoint if local else self.endpoint) + path
        return self.http.request(method, url, **kwargs)

    def multipart(
        self, tenant: Tenant, path: str, parts: list[tuple[str, bytes, str]], method: str = "POST"
    ) -> httpx.Response:
        return self.http.request(
            method,
            self.endpoint + path,
            headers={"x-api-key": tenant.keys["valid"], "x-request-id": "security-probe"},
            files=[(name, (None, content, mime)) for name, content, mime in parts],
        )

    def create(self, tenant: Tenant, path: str, body: Any, method: str = "POST") -> Any:
        answer = self.request(tenant, method, path, body=body)
        if not 200 <= answer.status_code < 300:
            raise RuntimeError(
                f"fixture {method} {path} failed: {answer.status_code} {answer.text}"
            )
        return protected(answer.json()) if answer.content else None

    def seed(self, label: str, organization: str) -> Tenant:
        workspace = self.admin("create-workspace", "--organization", organization, "--name", label)
        tenant = Tenant(label, {"workspace_id": workspace["id"], "organization_id": organization})
        for state in ("valid", "revoked", "expired"):
            created = self.admin("create-api-key", "--workspace", workspace["id"], "--name", state)
            tenant.keys[state] = created["key"]
            if state == "valid":
                tenant.ids["api_key_id"] = created["id"]
            else:
                column = "revoked_at" if state == "revoked" else "expires_at"
                self.sql(
                    f"UPDATE api_keys SET {column}=now()-interval '1 minute' "
                    f"WHERE id='{uuid.UUID(created['id'])}'"
                )
        ids = tenant.ids
        ids["run_id"] = uid()
        ids["trace_id"] = ids["run_id"]
        ids["thread_id"] = "thread-" + label
        start = timestamp(-60)
        run = {
            "id": ids["run_id"],
            "trace_id": ids["run_id"],
            "name": "security-seed",
            "run_type": "chain",
            "session_name": "security-seed",
            "start_time": start,
            "end_time": timestamp(-59),
            "inputs": {"q": "seed"},
            "outputs": {"a": "seed"},
            "extra": {"metadata": {"thread_id": ids["thread_id"]}},
            "dotted_order": datetime.fromisoformat(start.replace("Z", "+00:00")).strftime(
                "%Y%m%dT%H%M%S%fZ"
            )
            + ids["run_id"],
        }
        answer = self.multipart(
            tenant,
            "/langsmith/runs/multipart",
            [
                ("post." + ids["run_id"], json.dumps(run).encode(), "application/json"),
                (
                    "attachment." + ids["run_id"] + ".sample",
                    b"<script>fixture</script>",
                    "text/html",
                ),
            ],
        )
        if answer.status_code != 202:
            raise RuntimeError(f"run attachment fixture failed: {answer.status_code}")
        # Writes acknowledge durable visibility; the read also proves the fixture is usable.
        stored = self.create(tenant, f"/api/v1/runs/{ids['run_id']}", None, "GET")
        ids["project_id"] = stored["project_id"]
        ids["feedback_key"] = "quality-" + label
        ids["feedback_id"] = self.create(
            tenant,
            "/api/v1/feedback",
            {
                "run_id": ids["run_id"],
                "trace_id": ids["trace_id"],
                "project_id": ids["project_id"],
                "key": ids["feedback_key"],
                "score": 1,
            },
        )["id"]
        ids["dataset_id"] = self.create(tenant, "/api/v1/datasets", {"name": "security-data"})["id"]
        ids["example_id"] = uid()
        answer = self.multipart(
            tenant,
            f"/langsmith/v1/platform/datasets/{ids['dataset_id']}/examples",
            [
                (ids["example_id"], b"{}", "application/json"),
                (ids["example_id"] + ".inputs", b'{"q":"seed"}', "application/json"),
                (ids["example_id"] + ".outputs", b'{"a":"seed"}', "application/json"),
                (ids["example_id"] + ".attachment.sample", b"sample", "text/plain"),
            ],
        )
        if answer.status_code != 200:
            raise RuntimeError(f"example attachment fixture failed: {answer.status_code}")
        ids["version"], ids["tag"], ids["revision"] = 1, "tag-" + label, 1
        self.create(
            tenant, f"/api/v1/datasets/{ids['dataset_id']}/tags/{ids['tag']}", {"version": 1}, "PUT"
        )
        ids["as_of"] = timestamp()
        ids["replay_id"] = self.create(
            tenant,
            "/api/v1/replays",
            {"trace_id": ids["trace_id"], "run_id": ids["run_id"], "inputs": {"q": "mine"}},
        )["id"]
        ids["deletion_id"] = uid()
        self.sql(
            "INSERT INTO trace_deletions (id, workspace_id, trace_ids, requested_by, next_pass_at) "
            f"VALUES ('{uuid.UUID(ids['deletion_id'])}', '{uuid.UUID(ids['workspace_id'])}', "
            "'{}', 'security', now() + interval '1 hour')"
        )
        ids["credential_id"] = self.create(
            tenant,
            "/api/v1/provider-credentials",
            {
                "name": "security-provider",
                "api_key": "fake-security-canary-not-a-real-key",
                "base_url": "https://provider.invalid/v1",
                "default_model": "fake",
            },
        )["id"]
        evaluator = {
            "name": "security-evaluator",
            "kind": "code",
            "feedback_keys": ["quality"],
            "config": {"source": "def evaluate(run, example): return {'score': 1}"},
        }
        ids["evaluator_id"] = self.create(tenant, "/api/v1/evaluators", evaluator)["id"]
        ids["rule_id"] = self.create(
            tenant,
            "/api/v1/evaluator-rules",
            {
                "name": "security-rule",
                "evaluator_id": ids["evaluator_id"],
                "target_kind": "project",
                "project_id": ids["project_id"],
                "enabled": False,
            },
        )["id"]
        ids["queue_id"] = self.create(tenant, "/api/v1/annotation-queues", {"name": "security"})[
            "id"
        ]
        ids["item_id"] = self.create(
            tenant,
            f"/api/v1/annotation-queues/{ids['queue_id']}/items",
            {"run_ids": [ids["run_id"]]},
        )["items"][0]["id"]
        ids["experiment_id"] = self.create(
            tenant,
            "/langsmith/sessions",
            {"name": "security-experiment", "reference_dataset_id": ids["dataset_id"]},
        )["id"]
        ids["job_id"] = uid()
        self.sql(
            "INSERT INTO job_groups (fairness_key,workspace_id) VALUES "
            f"('{ids['workspace_id']}','{ids['workspace_id']}') ON CONFLICT DO NOTHING"
        )
        self.sql(
            "INSERT INTO jobs (id,workspace_id,kind,idempotency_key,payload,fairness_key) VALUES "
            f"('{ids['job_id']}','{ids['workspace_id']}','credential_check',"
            f"'security-{label}','{{}}','{ids['workspace_id']}')"
        )
        ids["name"], ids["field"], ids["index"] = "sample", "inputs", 0
        return tenant

    def merge_key_conflicts(self) -> list[dict[str, Any]]:
        """Stored events sharing one merge key with different content (MRG-019)."""
        columns = [
            row["name"]
            for row in self.ch(
                "SELECT name FROM system.columns WHERE database=currentDatabase() "
                "AND table='run_events' FORMAT JSONEachRow"
            )
        ]
        # toString(tuple) keeps NULLs apart from every value; a hash of them would be NULL.
        content = ",".join(f"`{column}`" for column in columns)
        return self.ch(
            f"SELECT workspace_id, run_id, event_id, uniqExact(toString(tuple({content}))) "
            "AS contents FROM run_events GROUP BY workspace_id, run_id, event_id, seq, kind, "
            "event_time HAVING contents > 1 FORMAT JSONEachRow"
        )

    def snapshot(self, workspace: str | None = None) -> dict[str, str]:
        """All persisted rows and blob bytes, without exposing their contents.

        Only credential last_used_at is excluded: authentication is documented
        to touch it. No updated_at, tombstone, job, version or payload is omitted.
        """
        selects = []
        for table in self.pg_tables:
            if not re.fullmatch(r"[a-z_]+", table):
                raise RuntimeError("unexpected database identifier")
            value = "to_jsonb(t)"
            if table in ("api_keys", "worker_tokens"):
                value += "-'last_used_at'"
            selects.append(
                f"SELECT '{table}' AS name, coalesce(jsonb_agg(v ORDER BY v::text),"
                f"'[]'::jsonb) AS rows FROM (SELECT {value} AS v FROM {table} t) s"
            )
        pg = self.sql(
            "SELECT json_object_agg(name, rows) FROM (" + " UNION ALL ".join(selects) + ") q"
        )
        if workspace is not None:
            pg = {
                table: [row for row in rows if row.get("workspace_id", workspace) == workspace]
                for table, rows in pg.items()
            }
        values = {
            "pg:" + key: hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()
            for key, value in pg.items()
        }
        for table in self.ch_tables:
            if not re.fullmatch(r"[a-z0-9_]+", table):
                raise RuntimeError("unexpected ClickHouse identifier")
            rows = sorted(
                json.dumps(row, sort_keys=True)
                for row in self.ch(f"SELECT * FROM {table} FORMAT JSONEachRow")
            )
            values["ch:" + table] = hashlib.sha256("\n".join(rows).encode()).hexdigest()
        for path in self.blobs.rglob("*"):
            if path.is_file():
                with path.open("rb") as stream:
                    values["blob:" + str(path.relative_to(self.blobs))] = hashlib.file_digest(
                        stream, "sha256"
                    ).hexdigest()
        return values
