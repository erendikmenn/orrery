"""Provider policy tests use invented responses, never real credentials."""

import pytest

from orrery_e2e import providers as p


@pytest.fixture
def available(monkeypatch):
    for provider in p.PROVIDERS:
        monkeypatch.setenv(provider.key_env, "fake-unit-test-key")
    monkeypatch.delenv("ORRERY_TEST_LLM_PROVIDER", raising=False)
    monkeypatch.delenv("ORRERY_TEST_MODEL", raising=False)
    monkeypatch.setattr(p.time, "sleep", lambda _: None)


@pytest.mark.parametrize("status", [401, 403, 429, 500])
def test_status_alone_never_means_exhaustion(status):
    assert not p.exhausted(status, {"error": {"message": "try again"}})


@pytest.mark.usefixtures("available")
def test_quota_advances_and_stays_on_next_provider(monkeypatch):
    calls = []

    def send(provider, body):
        calls.append(provider.name)
        if provider.name == "openai":
            return 429, {"error": {"code": "insufficient_quota"}}
        return 200, {"usage": {"total_tokens": 3}}

    monkeypatch.setattr(p, "_send", send)
    chain = p.Chain()
    assert chain.complete({})[0].name == "anthropic"
    assert chain.complete({})[0].name == "anthropic"
    assert calls == ["openai", "anthropic", "anthropic"]


@pytest.mark.usefixtures("available")
@pytest.mark.parametrize("status", [429, 500, 503])
def test_transient_retries_never_switch(monkeypatch, status):
    calls = []

    def send(provider, body):
        calls.append(provider.name)
        return status, {}

    monkeypatch.setattr(p, "_send", send)
    with pytest.raises(p.ProviderFailure, match="no fallback"):
        p.Chain().complete({})
    assert calls == ["openai"] * 4


@pytest.mark.usefixtures("available")
def test_pin_does_not_fall_back(monkeypatch):
    monkeypatch.setenv("ORRERY_TEST_LLM_PROVIDER", "anthropic")
    monkeypatch.setattr(
        p, "_send", lambda *_: (400, {"error": {"message": "credit balance is too low"}})
    )
    with pytest.raises(p.NoProvider):
        p.Chain().select()


def test_missing_keys_skip_without_network(monkeypatch):
    for provider in p.PROVIDERS:
        monkeypatch.delenv(provider.key_env, raising=False)
    monkeypatch.delenv("ORRERY_TEST_LLM_PROVIDER", raising=False)
    with pytest.raises(p.NoProvider):
        p.Chain().select()


@pytest.mark.usefixtures("available")
def test_invalid_pin_and_model_override(monkeypatch):
    monkeypatch.setenv("ORRERY_TEST_LLM_PROVIDER", "typo")
    with pytest.raises(p.ProviderFailure, match="invalid"):
        p.candidates()
    monkeypatch.setenv("ORRERY_TEST_MODEL", "explicit-model")
    assert p.PROVIDERS[0].model == "explicit-model"
