"""Shared configuration for orrery end-to-end tests."""

import os

OPENROUTER_BASE_URL = "https://openrouter.ai/api/v1"
DEFAULT_LLM_MODEL = "anthropic/claude-haiku-5.5"


def llm_model() -> str:
    """Model used for real LLM calls; override with ``ORRERY_TEST_MODEL``."""
    return os.environ.get("ORRERY_TEST_MODEL") or DEFAULT_LLM_MODEL


def has_openrouter_key() -> bool:
    """Whether ``OPENROUTER_API_KEY`` is set, without exposing its value."""
    return bool(os.environ.get("OPENROUTER_API_KEY"))
