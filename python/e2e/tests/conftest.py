import os

import pytest

from orrery_e2e.langsmith import clean_environment

# The suite must only ever talk to the orrery under test: drop the
# shell's LangSmith settings (keys, endpoints, projects) before the SDK
# reads and caches them.
clean_environment()


@pytest.fixture
def orrery_endpoint() -> str:
    """Base URL of the orrery under test; set by ``scripts/e2e.sh``."""
    endpoint = os.environ.get("ORRERY_E2E_ENDPOINT")
    if not endpoint:
        pytest.skip("ORRERY_E2E_ENDPOINT is not set; run the suite with `just e2e`")
    return endpoint.rstrip("/")


@pytest.fixture
def otlp_grpc_endpoint() -> str:
    """``host:port`` of the orrery under test's OTLP/gRPC listener."""
    endpoint = os.environ.get("ORRERY_E2E_OTLP_GRPC_ENDPOINT")
    if not endpoint:
        pytest.skip("ORRERY_E2E_OTLP_GRPC_ENDPOINT is not set; run the suite with `just e2e`")
    return endpoint


@pytest.fixture
def openrouter_api_key() -> str:
    """The OpenRouter API key; skips the test cleanly when it is not set.

    Never print, log or persist the returned value.
    """
    key = os.environ.get("OPENROUTER_API_KEY")
    if not key:
        pytest.skip("OPENROUTER_API_KEY is not set")
    return key


@pytest.fixture
def auth_orrery() -> tuple[str, str, str]:
    """The orrery that requires API keys, on the same stores as
    ``orrery_endpoint`` (whose supervised worker leases its jobs too):
    endpoint, the key of a workspace created for this run, URL signing
    key."""
    endpoint = os.environ.get("ORRERY_E2E_AUTH_ENDPOINT")
    key = os.environ.get("ORRERY_E2E_API_KEY")
    signing = os.environ.get("ORRERY_E2E_URL_SIGNING_KEY")
    if not (endpoint and key and signing):
        pytest.skip("the authenticated orrery is not configured; run the suite with `just e2e`")
    return endpoint.rstrip("/"), key, signing
