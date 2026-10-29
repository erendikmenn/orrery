"""Shared expected-value merge entry point for campaign consumers."""

from .model.merge import MergedRun, MergePolicy, depth, merge, merge_all

__all__ = ["MergePolicy", "MergedRun", "depth", "merge", "merge_all"]
