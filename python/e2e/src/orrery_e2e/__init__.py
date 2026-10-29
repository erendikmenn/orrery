"""Shared configuration for orrery end-to-end tests."""

from orrery_e2e import providers


def llm_model() -> str:
    """The model of the provider selected by the shared fixture."""
    return providers.model()
