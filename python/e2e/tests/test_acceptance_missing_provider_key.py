"""GOV-003: real provider tests skip before their bodies when the key is absent."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import httpx
import pytest

from orrery_e2e import providers

pytestmark = pytest.mark.e2e


def test_acceptance_missing_provider_key_skips_real_call_tests_cleanly(
    orrery_endpoint: str,
) -> None:
    assert httpx.get(f"{orrery_endpoint}/healthz").text == "ok"
    root = Path(__file__).resolve().parents[3]
    provider_env = {provider.key_env for provider in providers.PROVIDERS}
    result = subprocess.run(
        [
            sys.executable,
            "-m",
            "pytest",
            "-m",
            "e2e",
            "-q",
            "-rs",
            "--no-header",
            "e2e/tests/test_acceptance_provider_refusal.py",
            "e2e/tests/test_acceptance_sdk_provider_errors.py",
            "-k",
            "provider_refusal",
        ],
        cwd=root / "python",
        env={name: value for name, value in os.environ.items() if name not in provider_env},
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert result.returncode == 0
    assert "3 skipped" in result.stdout
    assert "1 deselected" in result.stdout
    assert "no usable LLM provider" in result.stdout
    assert "failed" not in result.stdout.lower()
    assert httpx.get(f"{orrery_endpoint}/healthz").text == "ok"
