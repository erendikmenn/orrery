"""CFG-016: audit real production Clippy refusal and safe alternatives."""

from __future__ import annotations

import os
import shutil
import subprocess
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]


@pytest.mark.parametrize(
    ("lint", "unsafe_body", "safe_body"),
    [
        ("unwrap_used", "value.unwrap()", "value.unwrap_or(0)"),
        ("expect_used", 'value.expect("missing")', "value.unwrap_or(0)"),
        ("panic", 'panic!("missing")', "value.unwrap_or(0)"),
        ("todo", "todo!()", "value.unwrap_or(0)"),
        ("unimplemented", "unimplemented!()", "value.unwrap_or(0)"),
        ("unreachable", "unreachable!()", "value.unwrap_or(0)"),
        ("indexing_slicing", "items[index]", "items.get(index).copied().unwrap_or(0)"),
    ],
)
def test_acceptance_production_clippy_policy_refuses_panics(
    tmp_path: Path, lint: str, unsafe_body: str, safe_body: str
) -> None:
    driver = shutil.which("clippy-driver")
    if driver is None:
        pytest.skip("Clippy is required for the compiler-policy audit")
    settings = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["lints"]["clippy"]
    assert settings[lint] in {"warn", "deny", "forbid"}
    for manifest in (ROOT / "crates").glob("*/Cargo.toml"):
        assert tomllib.loads(manifest.read_text())["lints"]["workspace"] is True

    def compile_body(label: str, body: str) -> tuple[subprocess.CompletedProcess[str], Path]:
        source = tmp_path / f"{label}.rs"
        artifact = tmp_path / f"{label}.rmeta"
        source.write_text(
            "#![allow(unused_variables)]\n"
            "pub fn checked(value: Option<u32>, items: &[u32], index: usize) -> u32 {"
            + body
            + "}\n"
        )
        result = subprocess.run(
            [
                driver,
                "--crate-type=lib",
                "--edition=2024",
                "--emit=metadata",
                f"--{settings[lint]}",
                f"clippy::{lint}",
                "-Dwarnings",
                str(source),
                "-o",
                str(artifact),
            ],
            cwd=ROOT,
            env={"PATH": os.environ.get("PATH", ""), "CLIPPY_CONF_DIR": str(ROOT)},
            text=True,
            capture_output=True,
            check=False,
            timeout=30,
        )
        return result, artifact

    accepted, artifact = compile_body("accepted", safe_body)
    assert accepted.returncode == 0, accepted.stderr
    assert artifact.is_file()
    assert artifact.stat().st_size > 0
    refused, artifact = compile_body("refused", unsafe_body)
    assert refused.returncode != 0
    assert f"clippy::{lint}" in refused.stderr.replace("-", "_")
    assert not artifact.exists()
