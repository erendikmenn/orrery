"""One-time local admin setup; probes themselves have SELECT grants only."""

import subprocess

import httpx

from .stack import CLICKHOUSE_PORT, PROJECT, ROOT


def readers() -> None:
    # Only the separately owned project's databases; fake local credentials.
    with httpx.Client(
        base_url=f"http://127.0.0.1:{CLICKHOUSE_PORT}",
        trust_env=False,
        auth=("orrery", "orrery-dev"),
    ) as client:
        for query in (
            "CREATE USER IF NOT EXISTS oracle_probe IDENTIFIED WITH no_password",
            "GRANT SELECT ON orrery.* TO oracle_probe",
            "GRANT SELECT ON system.columns TO oracle_probe",
        ):
            client.post("/", content=query).raise_for_status()
    script = """DO $$ BEGIN
      IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'oracle_probe') THEN
        CREATE ROLE oracle_probe LOGIN PASSWORD 'oracle-probe-local';
      END IF;
    END $$;
    GRANT CONNECT ON DATABASE orrery TO oracle_probe;
    GRANT USAGE ON SCHEMA public TO oracle_probe;
    GRANT SELECT ON ALL TABLES IN SCHEMA public TO oracle_probe;
    ALTER ROLE oracle_probe SET default_transaction_read_only = on;
    """
    subprocess.run(
        [
            "docker",
            "exec",
            "-i",
            PROJECT + "-postgres-1",
            "psql",
            "-U",
            "orrery",
            "-d",
            "orrery",
            "-v",
            "ON_ERROR_STOP=1",
        ],
        input=script,
        text=True,
        check=True,
        cwd=ROOT,
        capture_output=True,
    )
