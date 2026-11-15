"""Campaign child processes keep the build policy without inheriting credentials."""

from __future__ import annotations

import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from soak.common import PORT_NAMES
from soak.run import environment


def test_campaign_children_keep_build_policy_and_drop_provider_keys(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    for index, name in enumerate(PORT_NAMES):
        monkeypatch.setenv(name, str(30000 + index))
    monkeypatch.setenv("COMPOSE_PROJECT_NAME", "orrery-campaign-build-policy-1")
    monkeypatch.setenv("CARGO_INCREMENTAL", "1")
    monkeypatch.setenv("CARGO_PROFILE_DEV_DEBUG", "2")
    provider_keys = ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "OPENROUTER_API_KEY")
    for name in provider_keys:
        monkeypatch.setenv(name, "obviously-fake-local-dev")

    child = environment("build-policy-control")
    build_flags = {
        name: child.get(name) for name in ("CARGO_INCREMENTAL", "CARGO_PROFILE_DEV_DEBUG")
    }
    assert build_flags == {"CARGO_INCREMENTAL": "0", "CARGO_PROFILE_DEV_DEBUG": "0"}
    provider_names_retained = set(child).intersection(provider_keys)
    assert provider_names_retained == set()
    ports_retained = {name: child[name] for name in PORT_NAMES}
    assert ports_retained == {name: str(30000 + index) for index, name in enumerate(PORT_NAMES)}
    assert child["COMPOSE_PROJECT_NAME"] == "orrery-campaign-build-policy-1"
