import pytest

from orrery_e2e import DEFAULT_LLM_MODEL, has_openrouter_key, llm_model


def test_default_model_is_used_without_override(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("ORRERY_TEST_MODEL", raising=False)
    assert llm_model() == DEFAULT_LLM_MODEL


def test_model_override_from_environment(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("ORRERY_TEST_MODEL", "example/override-model")
    assert llm_model() == "example/override-model"


def test_key_detection_without_key(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("OPENROUTER_API_KEY", raising=False)
    assert has_openrouter_key() is False
