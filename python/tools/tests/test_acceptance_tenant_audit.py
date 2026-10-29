"""TEN-014: exercise the API's real Clippy policy with compile/refusal controls."""

from __future__ import annotations

import os
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]


@pytest.mark.parametrize(
    ("crate", "signature", "expression", "method"),
    [
        (
            "orrery_core",
            "",
            "orrery_core::ids::WorkspaceScope::new(orrery_core::ids::WorkspaceId::new_v7())",
            "orrery_core::ids::WorkspaceScope::new",
        ),
        (
            "orrery_meta",
            "value: &orrery_meta::Workspace",
            "value.scope()",
            "orrery_meta::Workspace::scope",
        ),
        (
            "orrery_blob",
            "value: &orrery_blob::SignedAttachment",
            "value.scope()",
            "orrery_blob::SignedAttachment::scope",
        ),
    ],
)
def test_acceptance_tenant_scope_minting_requires_explicit_clippy_exception(
    tmp_path: Path, crate: str, signature: str, expression: str, method: str
) -> None:
    """Use built dependencies; just check builds Rust before these Python audits."""
    driver = shutil.which("clippy-driver")
    if driver is None:
        pytest.skip("Clippy is required for the compiler-policy audit")
    dependencies = ROOT / "target" / "debug" / "deps"
    libraries = list(dependencies.glob(f"lib{crate}-*.rlib"))
    if not libraries:
        pytest.skip("build Rust dependencies first: cargo test --workspace --locked")
    library = max(libraries, key=lambda path: path.stat().st_mtime_ns)

    def compile_source(name: str, source: str) -> tuple[subprocess.CompletedProcess[str], Path]:
        path = tmp_path / f"{name}.rs"
        output = tmp_path / f"{name}.rmeta"
        path.write_text(source)
        result = subprocess.run(
            [
                driver,
                "--crate-type=lib",
                "--edition=2024",
                "--emit=metadata",
                "-L",
                f"dependency={dependencies}",
                "--extern",
                f"{crate}={library}",
                "-Dclippy::disallowed_methods",
                str(path),
                "-o",
                str(output),
            ],
            cwd=ROOT,
            env={
                "PATH": os.environ.get("PATH", ""),
                "CLIPPY_CONF_DIR": str(ROOT / "crates" / "orrery-api"),
            },
            text=True,
            capture_output=True,
            check=False,
            timeout=30,
        )
        return result, output

    # Merely accepting an already scoped/domain value is allowed.
    accepted, artifact = compile_source("accepted", f"pub fn handler({signature}) {{}}")
    assert accepted.returncode == 0, accepted.stderr
    assert artifact.is_file()
    assert artifact.stat().st_size > 0

    forbidden = f"pub fn handler({signature}) {{ let _ = {expression}; }}"
    rejected, artifact = compile_source("rejected", forbidden)
    assert rejected.returncode != 0
    assert f"use of a disallowed method `{method}`" in rejected.stderr
    assert not artifact.exists()

    # Authentication / signed download exceptions have to be explicit.
    exception, artifact = compile_source(
        "exception", "#[allow(clippy::disallowed_methods)]\n" + forbidden
    )
    assert exception.returncode == 0, exception.stderr
    assert artifact.is_file()
    assert artifact.stat().st_size > 0
