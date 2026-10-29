"""Exercise the pinned CLI against unregistered synthetic secrets, never real keys."""

from __future__ import annotations

import importlib.util
import json
import secrets
import sys
from pathlib import Path

import pytest

TOOLS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(TOOLS))
SPEC = importlib.util.spec_from_file_location("check_secrets", TOOLS / "check_secrets.py")
assert SPEC is not None
assert SPEC.loader is not None
scanner = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(scanner)


def test_planted_secret_is_caught_in_tree_and_deleted_history(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    scanner.git(tmp_path, "init", "--quiet")
    scanner.git(tmp_path, "config", "user.name", "Secret Scan Test")
    scanner.git(tmp_path, "config", "user.email", "test@example.invalid")
    (tmp_path / ".gitignore").write_text("target/\n")
    planted = tmp_path / "planted.txt"
    planted.write_text('github_token = "' + "ghp_" + secrets.token_hex(18) + '"\n')
    executable = scanner.tool("gitleaks")
    findings = scanner.working_tree(tmp_path, executable)
    assert findings
    assert "ghp_" not in json.dumps(findings)
    scanner.git(tmp_path, "add", ".gitignore", "planted.txt")
    scanner.git(tmp_path, "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", "plant canary")
    planted.unlink()
    scanner.git(tmp_path, "add", "planted.txt")
    scanner.git(tmp_path, "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", "remove canary")
    assert scanner.working_tree(tmp_path, executable) == []
    assert scanner.check(tmp_path) == 1
    output = capsys.readouterr().out
    assert "planted.txt" in output
    assert "finding_sha256" in output
    assert "ghp_" not in output


def test_shallow_history_fails_before_scanning(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(scanner, "git", lambda *_args: b"true\n")
    with pytest.raises(ValueError, match="full history"):
        scanner.check(Path("unused"))
