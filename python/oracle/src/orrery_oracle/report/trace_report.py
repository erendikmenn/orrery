"""Input → layers → output, with an explicit first broken boundary (campaign IO 9)."""

from collections.abc import Iterable
from dataclasses import dataclass, field
from decimal import Decimal
from typing import Literal

from ..model.canonical import Json, dumps

Status = Literal["pass", "fail", "known_divergence", "unchecked", "spec_gap"]
LAYERS = (
    ("Input", "producer→wire"),
    ("Wire answer", "wire→answer"),
    ("Archive", "input→archive"),
    ("Stored rows", "archive→events"),
    ("Blobs", "events→blobs"),
    ("Merged state", "events→state"),
    ("orrery reads", "state→orrery read"),
    ("LangSmith reads", "state→LangSmith read"),
    ("Trace assembly", "state→trace"),
    ("Query semantics", "state→query"),
    ("Aggregates", "state→aggregate"),
    ("Jobs and queue", "input→queue"),
    ("Derived writes", "queue→derived writes"),
    ("Metrics", "operations→metrics"),
    ("Replay", "archive→replay"),
    ("Logs", "operations→logs"),
)


def diff(expected: Json, observed: Json) -> list[Json]:
    """JSON-pointer differences; absent members are distinct from explicit null."""
    result: list[Json] = []
    pending = [("", expected, observed)]
    while pending:
        path, left, right = pending.pop()
        if isinstance(left, dict) and isinstance(right, dict):
            for key in sorted(left.keys() | right.keys(), reverse=True):
                child = path + "/" + key.replace("~", "~0").replace("/", "~1")
                if key not in left:
                    result.append({"path": child, "op": "add", "observed": right[key]})
                elif key not in right:
                    result.append({"path": child, "op": "remove", "expected": left[key]})
                else:
                    pending.append((child, left[key], right[key]))
        elif isinstance(left, list) and isinstance(right, list):
            for index in range(max(len(left), len(right)) - 1, -1, -1):
                child = path + "/" + str(index)
                if index >= len(left):
                    result.append({"path": child, "op": "add", "observed": right[index]})
                elif index >= len(right):
                    result.append({"path": child, "op": "remove", "expected": left[index]})
                else:
                    pending.append((child, left[index], right[index]))
        elif (
            isinstance(left, int | float | Decimal)
            and not isinstance(left, bool)
            and isinstance(right, int | float | Decimal)
            and not isinstance(right, bool)
        ):
            if Decimal(str(left)) != Decimal(str(right)):
                result.append({"path": path, "op": "replace", "expected": left, "observed": right})
        elif dumps(left) != dumps(right):
            result.append({"path": path, "op": "replace", "expected": left, "observed": right})
    return sorted(result, key=lambda row: str(row["path"]) if isinstance(row, dict) else "")


@dataclass(frozen=True)
class LayerCheck:
    layer: int
    status: Status
    expected: Json = None
    observed: Json = None
    note: str = ""
    ms: float | None = None
    artifacts: tuple[str, ...] = ()

    def to_json(self) -> dict[str, Json]:
        if not 0 <= self.layer < len(LAYERS):
            raise ValueError("layer must be L0 through L15")
        title, boundary = LAYERS[self.layer]
        return {
            "layer": f"L{self.layer}",
            "title": title,
            "boundary": boundary,
            "status": self.status,
            "expected": self.expected,
            "observed": self.observed,
            "diff": diff(self.expected, self.observed)
            if self.status in ("fail", "known_divergence")
            else [],
            "note": self.note,
            "ms": self.ms,
            "artifacts": list(self.artifacts),
        }


def compare(layer: int, expected: Json, observed: Json, *, note: str = "") -> LayerCheck:
    """Only an actual equality check earns pass; missing evidence remains unchecked."""
    return LayerCheck(
        layer, "fail" if diff(expected, observed) else "pass", expected, observed, note
    )


@dataclass(frozen=True)
class TraceReport:
    scenario: str
    title: str
    inputs: list[Json]
    checks: tuple[LayerCheck, ...]
    repro_command: str
    oplog: str
    workspace_id: str = ""
    seed: str = "hand-written"
    lane: str = "offline"
    commit: str = "unspecified"
    spec_refs: tuple[str, ...] = ("data-model.md#53-the-rule",)
    policies: dict[str, Json] = field(default_factory=dict)

    def to_json(self) -> dict[str, Json]:
        checks = list(self.checks)
        present = {check.layer for check in checks}
        checks.extend(
            LayerCheck(i, "unchecked", note="No evidence supplied in this core demo")
            for i in range(16)
            if i not in present
        )
        checks.sort(key=lambda check: check.layer)
        failure = next((check for check in checks if check.status == "fail"), None)
        verdict = (
            "fail"
            if failure
            else "known_divergence"
            if any(c.status == "known_divergence" for c in checks)
            else "spec_gap"
            if any(c.status == "spec_gap" for c in checks)
            else "incomplete"
            if any(c.status == "unchecked" for c in checks)
            else "pass"
        )
        return {
            "schema_version": 1,
            "scenario": self.scenario,
            "title": self.title,
            "seed": self.seed,
            "lane": self.lane,
            "commit": self.commit,
            "workspace_id": self.workspace_id,
            "inputs": self.inputs,
            "layers": [check.to_json() for check in checks],
            "verdict": verdict,
            "first_failing_boundary": LAYERS[failure.layer][1] if failure else None,
            "repro": {"oplog": self.oplog, "command": self.repro_command, "mode": "offline"},
            "spec_refs": list(self.spec_refs),
            "policies": self.policies,
        }


def merge_explanation(events: Iterable[tuple[str, str, bool]]) -> str:
    """Render field/key/winner rows supplied by the independent merge replay."""
    return (
        "\n".join(
            f"{field}: {key}" + (" ← winner" if winner else "") for field, key, winner in events
        )
        + "\n"
    )
