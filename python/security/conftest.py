import re
from collections.abc import Iterator
from datetime import UTC, datetime

import pytest

from security.stack import Stack


def pytest_addoption(parser: pytest.Parser) -> None:
    parser.addoption("--security-heavy", action="store_true", help="full-size and timed LIM cases")
    parser.addoption("--security-timing", action="store_true", help="idle-machine timing probes")
    parser.addoption(
        "--security-live", action="store_true", help="run against isolated real stores"
    )
    parser.addoption(
        "--security-real-llm", action="store_true", help="run the tiny real judge sample"
    )


@pytest.fixture(scope="session")
def stack(request: pytest.FixtureRequest) -> Iterator[Stack]:
    if not request.config.getoption("--security-live"):
        pytest.skip("live security lane: just security live")
    service = Stack()
    try:
        service.start()
        yield service
        assert service.merge_key_conflicts() == [], "MRG-019: one merge key, two contents"
    finally:
        service.close()


@pytest.fixture
def anyio_backend() -> str:
    return "asyncio"


@pytest.fixture
def depth_stack(request: pytest.FixtureRequest) -> Iterator[Stack]:
    if not request.config.getoption("--security-live"):
        pytest.skip("live security lane: just security live")
    service = Stack(port_offset=10)
    try:
        service.start()
        yield service
    finally:
        service.close()


def pytest_collection_modifyitems(items: list[pytest.Item]) -> None:
    for item in items:
        for mark in item.iter_markers("xfail"):
            reason = str(mark.kwargs.get("reason", ""))
            expiry = re.search(r"expires (\d{4}-\d{2}-\d{2})", reason)
            if expiry and datetime.now(UTC).date().isoformat() > expiry[1]:
                raise pytest.UsageError(f"expired security finding: {item.nodeid}: {reason}")
