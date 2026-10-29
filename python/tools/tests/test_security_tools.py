"""Security tool integrity checks, independent of network availability."""

from __future__ import annotations

import hashlib
import importlib.util
import io
import json
import sys
import tarfile
from pathlib import Path

import pytest

SPEC = importlib.util.spec_from_file_location(
    "security_tools", Path(__file__).resolve().parents[1] / "security_tools.py"
)
assert SPEC is not None
assert SPEC.loader is not None
security_tools = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = security_tools
SPEC.loader.exec_module(security_tools)


def archive(*, symlink: bool = False) -> bytes:
    output = io.BytesIO()
    with tarfile.open(fileobj=output, mode="w:gz") as bundle:
        member = tarfile.TarInfo("scanner")
        if symlink:
            member.type = tarfile.SYMTYPE
            member.linkname = "../../outside"
            bundle.addfile(member)
        else:
            member.size = 4
            bundle.addfile(member, io.BytesIO(b"tool"))
    return output.getvalue()


def test_checksum_is_required_before_reading_archive() -> None:
    bundle = archive()
    checksum = hashlib.sha256(bundle).hexdigest()
    assert security_tools.verified_binary(bundle, checksum, "scanner") == b"tool"
    with pytest.raises(ValueError, match="checksum mismatch"):
        security_tools.verified_binary(bundle + b"tampered", checksum, "scanner")


def test_archive_symlink_is_not_extracted() -> None:
    bundle = archive(symlink=True)
    with pytest.raises(ValueError, match="regular file"):
        security_tools.verified_binary(bundle, hashlib.sha256(bundle).hexdigest(), "scanner")


def test_standalone_binary_is_verified_on_every_use(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    source = tmp_path / "release-binary"
    source.write_bytes(b"synthetic binary")
    manifest = tmp_path / "tools.json"
    host = f"{security_tools.platform.system()}-{security_tools.platform.machine()}"
    manifest.write_text(
        json.dumps(
            {
                "scanner": {
                    "platforms": {
                        host: {
                            "url": source.as_uri(),
                            "sha256": hashlib.sha256(source.read_bytes()).hexdigest(),
                            "format": "binary",
                        }
                    }
                }
            }
        )
    )
    monkeypatch.setattr(security_tools, "MANIFEST", manifest)
    monkeypatch.setattr(security_tools, "CACHE", tmp_path / "cache")
    executable = security_tools.tool("scanner")
    assert executable.read_bytes() == source.read_bytes()
    assert executable.stat().st_mode & 0o700 == 0o700
    assert list(executable.parent.iterdir()) == [executable]
    executable.write_bytes(b"tampered")
    with pytest.raises(ValueError, match="checksum mismatch"):
        security_tools.tool("scanner")


def test_scanner_environment_does_not_inherit_credentials(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("ORRERY_API_KEY", "synthetic-test-only")
    monkeypatch.setenv("GITHUB_TOKEN", "synthetic-test-only")
    assert "ORRERY_API_KEY" not in security_tools.clean_environment()
    assert "GITHUB_TOKEN" not in security_tools.clean_environment()
