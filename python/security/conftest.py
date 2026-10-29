from collections.abc import Iterator

import pytest

from security.stack import Stack


def pytest_addoption(parser: pytest.Parser) -> None:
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
