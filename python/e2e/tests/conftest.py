import os
from collections import Counter

import pytest
from _pytest.terminal import TerminalReporter

from orrery_e2e import providers
from orrery_e2e.langsmith import clean_environment
from orrery_e2e.secrets import SecretText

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
def auth_orrery() -> tuple[str, str, str]:
    """The orrery that requires API keys, on the same stores as
    ``orrery_endpoint`` (whose supervised worker leases its jobs too):
    endpoint, the key of a workspace created for this run, URL signing
    key."""
    endpoint = os.environ.get("ORRERY_E2E_AUTH_ENDPOINT")
    if not (
        endpoint
        and os.environ.get("ORRERY_E2E_API_KEY")
        and os.environ.get("ORRERY_E2E_URL_SIGNING_KEY")
    ):
        pytest.skip("the authenticated orrery is not configured; run the suite with `just e2e`")
    return (
        endpoint.rstrip("/"),
        SecretText(os.environ["ORRERY_E2E_API_KEY"]),
        SecretText(os.environ["ORRERY_E2E_URL_SIGNING_KEY"]),
    )


@pytest.fixture
def llm_provider(request: pytest.FixtureRequest) -> providers.Provider:
    """Probe the next eligible provider; expose only public configuration."""
    try:
        provider = providers.chain.select()
    except providers.NoProvider as error:
        pytest.skip(str(error))
    request.node.user_properties.append(("llm_provider", provider.name))
    request.node.user_properties.append(("llm_model", provider.model))
    return provider


def pytest_terminal_summary(terminalreporter: TerminalReporter) -> None:
    """Show provider attribution even when pytest captures successful output."""
    counts: Counter[tuple[str, str]] = Counter()
    for reports in terminalreporter.stats.values():
        for report in reports:
            if getattr(report, "when", None) != "call":
                continue
            properties = dict(report.user_properties)
            if "llm_provider" in properties:
                counts[(properties["llm_provider"], properties["llm_model"])] += 1
    for (provider, model), count in sorted(counts.items()):
        terminalreporter.write_line(f"LLM provider={provider} model={model}: {count} test(s)")
