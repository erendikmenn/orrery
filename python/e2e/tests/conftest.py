import os

import pytest


@pytest.fixture
def openrouter_api_key() -> str:
    """The OpenRouter API key; skips the test cleanly when it is not set.

    Never print, log or persist the returned value.
    """
    key = os.environ.get("OPENROUTER_API_KEY")
    if not key:
        pytest.skip("OPENROUTER_API_KEY is not set")
    return key
