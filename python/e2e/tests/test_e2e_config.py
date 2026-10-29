import pytest

from orrery_e2e import llm_model, providers
from orrery_e2e.secrets import SecretText


def test_default_model_is_used_without_override(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("ORRERY_TEST_MODEL", raising=False)
    monkeypatch.setattr(providers.chain, "selected", providers.PROVIDERS[0])
    assert llm_model() == "gpt-4.1-nano"


def test_model_override_from_environment(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("ORRERY_TEST_MODEL", "example/override-model")
    monkeypatch.setattr(providers.chain, "selected", providers.PROVIDERS[0])
    assert llm_model() == "example/override-model"


def test_authentication_fixture_values_are_redacted_in_nested_diagnostics() -> None:
    secret = SecretText("fake-fixture-secret")
    assert repr(secret) == "SecretText([redacted])"
    assert "fake-fixture-secret" not in repr(("endpoint", secret, {"signing": secret}))
    # Header consumers still receive the exact bytes needed for authentication.
    assert secret.encode("ascii") == b"fake-fixture-secret"
