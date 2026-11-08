"""Fail a CrewAI lab run that started a Chroma client.

CrewAI imports chromadb at load time, so that import alone means nothing. These
modules load only when a client starts, and stay loaded after it closes. Their
absence says this run used no Chroma client. It is a tripwire, not the
protection: the OSV gate holds that by what the lock must not contain.

Standard library only, and it imports nothing it names.
"""

from __future__ import annotations

from collections.abc import Iterable

CLIENT_MODULES = frozenset(
    {
        "chromadb_rust_bindings",
        "chromadb.api.rust",
        "chromadb.api.fastapi",
        "chromadb.api.async_fastapi",
    }
)


def started_clients(modules: Iterable[str]) -> list[str]:
    """The client modules among ``modules``, such as the keys of ``sys.modules``."""
    return sorted(CLIENT_MODULES.intersection(modules))
