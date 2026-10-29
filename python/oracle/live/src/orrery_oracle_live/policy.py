"""Explicit alternatives for contract gaps; never inferred from observed values."""

from dataclasses import dataclass
from typing import Literal


@dataclass(frozen=True)
class Policy:
    has_start: Literal["langsmith", "all_starts"] = "all_starts"
    missing_parent_time: Literal["earliest_child", "current_child"] = "earliest_child"
    error_encoding: Literal["json", "raw"] = "json"


DEFAULT_POLICY = Policy()
