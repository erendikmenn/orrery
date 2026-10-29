"""Checksum-verified, repository-local security tools; no system installation."""

from __future__ import annotations

import hashlib
import io
import json
import os
import platform
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.request
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = Path(__file__).with_suffix(".json")
CACHE = ROOT / "target" / "security-tools"


def clean_environment() -> dict[str, str]:
    """Do not pass provider, application or GitHub secrets to scanners."""
    names = ("PATH", "HOME", "TMPDIR", "SYSTEMROOT", "SSL_CERT_FILE", "SSL_CERT_DIR")
    return {name: os.environ[name] for name in names if name in os.environ}


def verified_binary(archive: bytes, checksum: str, member: str | None) -> bytes:
    if hashlib.sha256(archive).hexdigest() != checksum:
        raise ValueError("security tool archive checksum mismatch")
    if member is None:
        return archive
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as bundle:
        entry = bundle.getmember(member)
        if not entry.isfile() or entry.size > 200 * 1024 * 1024:
            raise ValueError("security tool archive member is not a bounded regular file")
        stream = bundle.extractfile(entry)
        if stream is None:
            raise ValueError("security tool archive member is missing")
        return stream.read()


def atomic_write(path: Path, content: bytes, mode: int) -> None:
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as temporary:
        temporary_path = Path(temporary.name)
        try:
            temporary.write(content)
            temporary.flush()
            temporary_path.chmod(mode)
            temporary_path.replace(path)
        finally:
            temporary_path.unlink(missing_ok=True)


def tool(name: str) -> Path:
    manifest: dict[str, Any] = json.loads(MANIFEST.read_text())
    specification = manifest[name]
    host = f"{platform.system()}-{platform.machine()}"
    if host not in specification["platforms"]:
        raise ValueError(f"no reviewed {name} binary for {host}")
    artifact = specification["platforms"][host]
    directory = CACHE / name / str(artifact["sha256"])
    directory.mkdir(parents=True, exist_ok=True)
    raw_binary = artifact.get("format") == "binary"
    archive_path = directory / (name if raw_binary else "archive.tar.gz")
    if archive_path.is_symlink():
        raise ValueError("security tool download must not be a symlink")
    if archive_path.exists():
        archive = archive_path.read_bytes()
    else:
        with urllib.request.urlopen(artifact["url"], timeout=60) as response:
            archive = response.read(100 * 1024 * 1024 + 1)
        if len(archive) > 100 * 1024 * 1024:
            raise ValueError("security tool download exceeds 100 MiB")
    binary = verified_binary(
        archive, artifact["sha256"], None if raw_binary else artifact["member"]
    )
    if not raw_binary and not archive_path.exists():
        atomic_write(archive_path, archive, 0o600)
    executable = directory / name
    if executable.is_symlink():
        raise ValueError("security tool executable must not be a symlink")
    if not executable.exists() or executable.read_bytes() != binary:
        atomic_write(executable, binary, 0o700)
    return executable


def workflows() -> int:
    files = sorted(str(path) for path in (ROOT / ".github/workflows").glob("*.y*ml"))
    if not files:
        raise ValueError("no GitHub workflows found")
    commands = (
        [str(tool("actionlint")), "-shellcheck=", "-pyflakes=", *files],
        [str(tool("zizmor")), "--offline", "--no-progress", "--format", "plain", *files],
    )
    for command in commands:
        subprocess.run(command, cwd=ROOT, env=clean_environment(), check=True)
    return 0


def main() -> int:
    started = time.monotonic()
    try:
        if sys.argv[1:] != ["workflows"]:
            print("usage: security_tools.py workflows", file=sys.stderr)
            return 2
        return workflows()
    except (OSError, ValueError, KeyError, tarfile.TarError, subprocess.CalledProcessError):
        print("security tools: verification or execution failed", file=sys.stderr)
        return 1
    finally:
        print(f"security tools: {time.monotonic() - started:.2f}s", flush=True)


if __name__ == "__main__":
    sys.exit(main())
