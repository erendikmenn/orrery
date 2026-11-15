"""Exercise the pinned CLI against unregistered synthetic secrets, never real keys."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import re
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


@pytest.mark.parametrize(
    ("relative_path", "different_value", "detected"),
    [
        ("ui/src/features/settings/api-keys.test.tsx", False, False),
        ("ui/src/features/settings/api-keys.test.tsx", True, True),
        ("ui/src/features/settings/other.test.tsx", False, True),
    ],
    ids=["exact-display-fixture", "different-value", "different-path"],
)
def test_ui_fixture_exception_needs_its_path_and_exact_value(
    tmp_path: Path, relative_path: str, different_value: bool, detected: bool
) -> None:
    """A mock display response is exempt; adjacent canaries remain detectable."""
    fixture = scanner.ROOT / "ui/src/features/settings/api-keys.test.tsx"
    declaration = re.search(r'^const SECRET = ("(?:\\.|[^"\\])*");$', fixture.read_text(), re.M)
    assert declaration is not None
    display_value = json.loads(declaration[1])
    # This exception cannot be changed to a value with a usable API-key format.
    assert not re.fullmatch(r"orr_[a-z2-7]{12}_[A-Za-z0-9_-]{43}", display_value)
    # A fixed, unregistered input makes the detector's positive control reproducible.
    value = (
        "a" + hashlib.sha512(b"orrery unregistered generic canary").hexdigest()
        if different_value
        else display_value
    )

    scanner.git(tmp_path, "init", "--quiet")
    scanner.git(tmp_path, "config", "user.name", "Secret Scan Test")
    scanner.git(tmp_path, "config", "user.email", "test@example.invalid")
    (tmp_path / ".gitignore").write_text("target/\n")
    planted = tmp_path / relative_path
    planted.parent.mkdir(parents=True)
    planted.write_text(f"const SECRET = {json.dumps(value)};\n")
    executable = scanner.tool("gitleaks")
    findings = scanner.working_tree(tmp_path, executable)
    assert bool(findings) is detected
    assert all(finding["RuleID"] == "generic-api-key" for finding in findings)
    assert value not in json.dumps(findings)

    scanner.git(tmp_path, "add", ".gitignore", relative_path)
    scanner.git(tmp_path, "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", "plant canary")
    planted.unlink()
    scanner.git(tmp_path, "add", relative_path)
    scanner.git(tmp_path, "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", "remove canary")
    assert scanner.working_tree(tmp_path, executable) == []
    history = scanner.scan(executable, tmp_path, "git", tmp_path)
    assert bool(history) is detected
    assert all(finding["RuleID"] == "generic-api-key" for finding in history)
    assert value not in json.dumps(history)
