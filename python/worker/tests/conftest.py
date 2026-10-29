import sys
from pathlib import Path

import pytest

# The fake orrery is a helper module of these tests.
sys.path.insert(0, str(Path(__file__).parent))


@pytest.fixture
def anyio_backend() -> str:
    """The worker runs on asyncio."""
    return "asyncio"
