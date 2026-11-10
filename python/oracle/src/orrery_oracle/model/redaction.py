"""Data-model 4.4 identity attribute redaction, independent of the product code.

The default and reserved key lists come from the shared contract file, read
here with no dependency on the Rust crates.

Spec: data-model.md#44-personal-data
"""

import json
from dataclasses import dataclass
from pathlib import Path
from typing import Any


def _shared() -> dict[str, Any]:
    root = Path(__file__).resolve()
    for parent in root.parents:
        candidate = parent / "docs/contracts/identity-attributes-v1.json"
        if candidate.exists():
            value: dict[str, Any] = json.loads(candidate.read_text())
            return value
    raise FileNotFoundError("docs/contracts/identity-attributes-v1.json")


_FILE = _shared()
DEFAULT_REDACTED: frozenset[str] = frozenset(_FILE["default_redacted"])
RESERVED: frozenset[str] = frozenset(_FILE["reserved"])
MAX_DROP_KEYS = 64
MAX_KEY_BYTES = 128


@dataclass(frozen=True)
class Policy:
    """A workspace's adjustment of the default set.

    Spec: data-model.md#44-personal-data
    """

    keep_keys: frozenset[str] = frozenset()
    drop_keys: frozenset[str] = frozenset()

    def effective(self) -> frozenset[str]:
        """The keys removed: the defaults, minus keeps, plus drops.

        Spec: data-model.md#44-personal-data
        """
        return (DEFAULT_REDACTED - self.keep_keys) | self.drop_keys

    def fallback(self) -> frozenset[str]:
        """The set when the metadata store is unreachable: no fewer removals.

        Spec: data-model.md#44-personal-data
        """
        return DEFAULT_REDACTED | self.drop_keys


def valid_policy(keep_keys: list[str], drop_keys: list[str]) -> bool:
    """Whether a policy holds what a change may name.

    Spec: data-model.md#44-personal-data
    """
    if not set(keep_keys) <= DEFAULT_REDACTED or len(set(drop_keys)) > MAX_DROP_KEYS:
        return False
    return all(
        key and len(key.encode()) <= MAX_KEY_BYTES and key not in RESERVED for key in drop_keys
    )


def redact(attributes: dict[str, Any], keys: frozenset[str]) -> tuple[dict[str, Any], list[str]]:
    """Top-level exact key removal; the removed keys, sorted.

    Spec: data-model.md#44-personal-data
    """
    removed = sorted(key for key in attributes if key in keys)
    return {key: value for key, value in attributes.items() if key not in keys}, removed
