"""Independent read-only SQL/blob observations with a pinned physical schema.

Spec: campaign IO 4.2; data-model 8.2-8.4, 12.
"""

import asyncio
import hashlib
import json
from pathlib import Path
from uuid import UUID

import asyncpg
import httpx
import zstandard

from orrery_oracle.model.archive import ArchiveRecord, read_segment
from orrery_oracle.model.canonical import Json, canonical_bytes, loads
from orrery_oracle.model.offload import parse_pointer, verify_payload

from .drivers import object_json
from .stack import CLICKHOUSE_PORT, POSTGRES_PORT

SQL = Path(__file__).with_name("sql")
PIN = Path(__file__).with_name("schema.json")


class SchemaChanged(RuntimeError):
    """Refuse to reinterpret a migrated database using an obsolete adapter."""


class Probes:
    def __init__(self, blobs: Path) -> None:
        self.blobs = blobs.resolve()
        self.ch = httpx.Client(
            base_url=f"http://127.0.0.1:{CLICKHOUSE_PORT}",
            trust_env=False,
            auth=("oracle_probe", ""),
            timeout=30,
        )
        self.segments: dict[Path, list[ArchiveRecord]] = {}
        self.used: set[UUID] = set()

    def close(self) -> None:
        self.ch.close()

    def clickhouse(self, name: str, **parameters: str) -> list[dict[str, Json]]:
        query = (SQL / (name + ".sql")).read_text()
        response = self.ch.post(
            "/",
            params={
                "readonly": "1",
                "output_format_json_quote_64bit_integers": "0",
                **{"param_" + key: value for key, value in parameters.items()},
            },
            content=query + " FORMAT JSONEachRow",
        )
        response.raise_for_status()
        # Only a newline ends a row: `splitlines` also breaks at U+0085, left unescaped here.
        return [object_json(loads(line)) for line in response.text.split("\n") if line]

    async def _postgres(self, name: str, workspace: UUID | None) -> list[dict[str, Json]]:
        conn = await asyncpg.connect(
            host="127.0.0.1",
            port=POSTGRES_PORT,
            user="oracle_probe",
            password="oracle-probe-local",
            database="orrery",
            server_settings={"default_transaction_read_only": "on"},
        )
        try:
            async with conn.transaction(readonly=True):
                rows = await conn.fetch(
                    (SQL / (name + ".sql")).read_text(), *([] if workspace is None else [workspace])
                )
                return [object_json(loads(json.dumps(dict(row)))) for row in rows]
        finally:
            await conn.close()

    def postgres(self, name: str, workspace: UUID | None = None) -> list[dict[str, Json]]:
        return asyncio.run(self._postgres(name, workspace))

    def fingerprint(self) -> dict[str, Json]:
        structure: dict[str, Json] = {
            "clickhouse_columns": list(self.clickhouse("ch_schema")),
            "clickhouse_migrations": list(self.clickhouse("ch_versions")),
            "postgres_columns": list(self.postgres("pg_schema")),
            "postgres_migrations": list(self.postgres("pg_versions")),
        }
        return {
            "sha256": hashlib.sha256(canonical_bytes(structure)).hexdigest(),
            "structure": structure,
        }

    def validate_schema(self) -> None:
        actual = self.fingerprint()
        if not PIN.exists() or loads(PIN.read_text()) != actual:
            raise SchemaChanged(
                "schema fingerprint changed: update probes for the new migration; "
                "capture-schema is an explicit review action"
            )

    def archives(self, workspace: str) -> list[ArchiveRecord]:
        UUID(workspace)
        root = self.blobs / "archive/v1" / workspace
        for path in root.rglob("*.seg.zst"):
            if path not in self.segments:
                self.segments[path] = list(
                    read_segment(path.read_bytes(), key=path.relative_to(self.blobs).as_posix())
                )
        return [
            record
            for path, records in self.segments.items()
            if path.is_relative_to(root)
            for record in records
            if str(record.envelope.workspace_id) == workspace
        ]

    def forget(self, workspaces: list[str]) -> None:
        """Drop the decoded segments of finished workspaces: a long campaign keeps no
        archive of a sequence it no longer checks in memory."""
        roots = [self.blobs / "archive/v1" / workspace for workspace in workspaces]
        for path in [path for path in self.segments if any(path.is_relative_to(r) for r in roots)]:
            del self.segments[path]

    def archive(self, workspace: str, body: bytes) -> ArchiveRecord:
        matches = [
            record
            for record in self.archives(workspace)
            if record.body == body and record.envelope.request_id not in self.used
        ]
        if len(matches) != 1:
            raise ValueError(f"C1: expected one unused archive record, found {len(matches)}")
        self.used.add(matches[0].envelope.request_id)
        return matches[0]

    def blob(self, pointer: str) -> bytes:
        parsed = parse_pointer(pointer)
        path = (self.blobs / parsed.key).resolve()
        if not path.is_relative_to(self.blobs):
            raise ValueError("blob pointer escapes the campaign store")
        content = zstandard.ZstdDecompressor().decompress(path.read_bytes())
        verify_payload(parsed, content)
        return content
