"""Record exactly which independent model and written contracts a run used."""

import hashlib
import subprocess

from orrery_oracle.model.canonical import Json

from .stack import ROOT


def capture() -> dict[str, Json]:
    revision = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=ROOT, check=True, capture_output=True, text=True
    ).stdout.strip()
    files = [
        *(ROOT / "python/oracle/src").rglob("*.py"),
        *(ROOT / "python/oracle/live/src").rglob("*.py"),
        *(ROOT / "python/oracle/live/src").rglob("*.sql"),
        *(ROOT / "docs/contracts").glob("*.md"),
        ROOT / "docs/architecture.md",
        ROOT / "api/openapi.yaml",
        ROOT / "python/oracle/live/uv.lock",
        ROOT / "python/oracle/live/src/orrery_oracle_live/schema.json",
    ]
    hashes: dict[str, Json] = {
        path.relative_to(ROOT).as_posix(): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in sorted(files)
    }
    return {"revision": revision, "files_sha256": hashes}
