"""Independent live audit of stored leaf usage against the gateway's provider ledger."""

from __future__ import annotations

from typing import Any

from orrery_e2e import api


def leaf_usage(rows: list[dict[str, Any]], *, vercel: bool = False) -> tuple[int, int]:
    by_id = {row["id"]: row for row in rows}
    candidates: dict[str, tuple[int, int]] = {}
    for row in rows:
        if vercel:
            attrs = row["attributes"].get("span", {})
            incoming = attrs.get("gen_ai.usage.input_tokens")
            outgoing = attrs.get("gen_ai.usage.output_tokens")
        else:
            incoming, outgoing = row.get("prompt_tokens"), row.get("completion_tokens")
        if incoming is not None or outgoing is not None:
            assert isinstance(incoming, int)
            assert incoming >= 0
            assert isinstance(outgoing, int)
            assert outgoing >= 0
            candidates[row["id"]] = incoming, outgoing
    assert candidates, "no usable stored token counts"
    # API ancestors and some framework wrappers repeat their children's usage.
    # Keep only deepest usage-bearing nodes; do not add their rollups again.
    ancestors = set()
    for run_id in candidates:
        parent = by_id[run_id]["parent_run_id"]
        seen = {run_id}
        while parent:
            assert parent not in seen, "cycle in stored run tree"
            seen.add(parent)
            ancestors.add(parent)
            parent = by_id[parent]["parent_run_id"]
    leaves = [usage for run_id, usage in candidates.items() if run_id not in ancestors]
    return sum(p for p, _ in leaves), sum(c for _, c in leaves)


def audit(endpoint: str, result: dict[str, Any]) -> dict[str, Any]:
    rows = [api.run(endpoint, row["id"]) for row in result["runs"]]
    actual = leaf_usage(rows, vercel=result["app"] == "vercel")
    expected = (
        sum(c["usage"]["prompt_tokens"] for c in result["calls"]),
        sum(c["usage"]["completion_tokens"] for c in result["calls"]),
    )
    assert actual == expected, (result["app"], actual, expected)
    return {
        "prompt_tokens": actual[0],
        "completion_tokens": actual[1],
        "path": "raw GenAI attributes" if result["app"] == "vercel" else "normalized fields",
    }
