"""API-018: the real contract passes; a broken copy fails the same CLI."""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[3]


def test_acceptance_openapi_cli_accepts_contract_and_refuses_missing_operation_id(
    tmp_path: Path,
) -> None:
    contract = ROOT / "api" / "openapi.yaml"
    command = [sys.executable, str(ROOT / "python" / "tools" / "lint_openapi.py")]
    valid = subprocess.run(
        [*command, str(contract)],
        cwd=ROOT,
        text=True,
        capture_output=True,
        check=False,
        timeout=60,
    )
    assert valid.returncode == 0, valid.stderr
    assert "valid OpenAPI 3.1, contract rules pass" in valid.stdout
    assert valid.stderr == ""
    document = yaml.safe_load(contract.read_text())
    path, item = next(iter(document["paths"].items()))
    method = next(key for key in item if key in {"get", "post", "patch", "put", "delete"})
    removed = item[method].pop("operationId")
    assert isinstance(removed, str)
    invalid = tmp_path / "invalid.yaml"
    invalid.write_text(yaml.safe_dump(document))
    refused = subprocess.run(
        [*command, str(invalid)],
        cwd=ROOT,
        text=True,
        capture_output=True,
        check=False,
        timeout=60,
    )
    assert refused.returncode == 1
    assert f"{method.upper()} {path}: missing operationId" in refused.stdout
    assert "problem(s)" in refused.stderr
    assert yaml.safe_load(contract.read_text())["paths"][path][method]["operationId"] == removed
