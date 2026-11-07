"""Mock against reality, one row per difference, each with a class and its evidence.

A row names the layer, the dimension and the value on both sides, for one twin and
the real runs of its scenario and channel. Rows with the same meaning then become
one finding. Every finding gets exactly one of four classes; a row no rule explains
stays `unclassified`, and the report fails, so nothing is waved through.
"""

import json
import re
from collections import Counter, defaultdict
from collections.abc import Callable
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any

from .artifacts import read_case

ORRERY_BUG = "orrery bug"
CONTRACT_GAP = "oracle or contract gap"
MOCK_UNREALISTIC = "mock unrealistic"
MODEL_VARIANCE = "expected model variance"
UNCLASSIFIED = "unclassified"
CLASSES = (ORRERY_BUG, CONTRACT_GAP, MOCK_UNREALISTIC, MODEL_VARIANCE)
# Classes that say nothing is wrong with orrery, and so can never explain a failed check.
HARMLESS = (MOCK_UNREALISTIC, MODEL_VARIANCE)
# In an oracle check's note: the two lists hold the same things in another order.
ORDER_ONLY = "same members in another order"
FAILED_JOBS = ("L11.jobs.by_status.failed", "L11.jobs.by_status.dead")
LOG_FINDINGS = ("L15.logs.warnings_and_errors", "L15.logs.payload_text_in_logs")
TWINS_BY_CHANNEL = {
    "langsmith": ("e2e-langsmith", "oracle-multipart"),
    "otel": ("e2e-otlp", "oracle-otlp"),
    "native": ("lab-raw-otel",),
}


@dataclass(frozen=True)
class Row:
    """One difference between a twin and the real runs that stand opposite it."""

    layer: str
    dimension: str
    name: str
    item: str
    scenario: str
    channel: str
    twin: str
    mock: Any
    real: dict[str, list[Any]]
    real_only: bool = False
    mock_only: bool = False
    failures: tuple[str, ...] = ()  # What the real side's failed checks of this layer said.

    @property
    def key(self) -> str:
        suffix = f":{self.item}" if self.item else ""
        return f"{self.layer}.{self.dimension}.{self.name}{suffix}"

    @property
    def direction(self) -> str:
        if self.real_only:
            return "real_only"
        if self.mock_only:
            return "mock_only"
        return "partial" if self.item else "value"

    @property
    def subject(self) -> str:
        """What a rule's pattern is searched in."""
        return f"{self.twin}|{self.key}|{self.direction}"

    @property
    def values(self) -> list[Any]:
        return [value for values in self.real.values() for value in values]

    @property
    def varies_within_a_model(self) -> bool:
        return any(len({_text(value) for value in values}) > 1 for values in self.real.values())

    @property
    def varies_across_models(self) -> bool:
        return len({_text(value) for value in self.values}) > 1


def _text(value: Any) -> str:
    return json.dumps(value, sort_keys=True, default=str)


def carries_failure(row: Row) -> bool:
    """A real side that failed a check. No fixture's shortcoming or model's mood explains it."""
    values = row.values
    if row.dimension == "oracle":
        return "fail" in values
    if row.key == "L14.replay.same_reads":
        return False in values
    if row.key in (*FAILED_JOBS, *LOG_FINDINGS, "L6.truth.facts_missed"):
        return any(value for value in values)
    return False


def flatten(layers: dict[str, Any]) -> dict[tuple[str, str, str], Any]:
    """Layer, dimension and name to a leaf; a mapping's members are leaves of their own."""
    leaves: dict[tuple[str, str, str], Any] = {}
    for layer, dimensions in layers.items():
        for dimension, names in dimensions.items():
            for name, value in names.items():
                if isinstance(value, dict):
                    for member, inner in value.items():
                        leaves[(layer, dimension, f"{name}.{member}")] = inner
                else:
                    leaves[(layer, dimension, name)] = value
    return leaves


def compare(
    mock: dict[str, Any], real: list[dict[str, Any]], scenario: str, channel: str, twin: str
) -> list[Row]:
    """Every leaf where a twin and its real runs do not say the same thing."""
    mock_leaves = flatten(mock["layers"])
    real_leaves = [(item["case"]["source"], flatten(item["layers"])) for item in real]
    said = {
        layer: tuple(
            sorted(
                {
                    text
                    for item in real
                    for text, _ in item.get("oracle", {}).get("failures", [])
                    if text.startswith(layer + " ")
                }
            )
        )
        for layer in mock["layers"].keys() | {key for item in real for key in item["layers"]}
    }
    truth = tuple(sorted({text for item in real for text in item.get("truth_misses", ())}))
    keys = set(mock_leaves)
    for _, leaves in real_leaves:
        keys |= set(leaves)
    rows: list[Row] = []
    for key in sorted(keys):
        layer, dimension, name = key
        failures = {"oracle": said.get(layer, ()), "truth": truth}.get(dimension, ())
        values: dict[str, list[Any]] = defaultdict(list)
        for model, leaves in real_leaves:
            values[model].append(leaves.get(key))
        left = mock_leaves.get(key)
        flat = [value for group in values.values() for value in group]
        lists = [value for value in [left, *flat] if isinstance(value, list)]
        if lists:
            members = {member for value in lists for member in value}
            for member in sorted(members, key=str):
                seen = {
                    model: [member in (value or []) for value in group]
                    for model, group in values.items()
                }
                in_mock = member in (left or [])
                in_real = [hit for group in seen.values() for hit in group]
                if in_mock and all(in_real):
                    continue
                rows.append(
                    Row(
                        layer,
                        dimension,
                        name,
                        str(member),
                        scenario,
                        channel,
                        twin,
                        in_mock,
                        dict(seen),
                        real_only=not in_mock,
                        mock_only=in_mock and not any(in_real),
                        failures=failures,
                    )
                )
        elif any(_text(value) != _text(left) for value in flat):
            rows.append(
                Row(
                    layer,
                    dimension,
                    name,
                    "",
                    scenario,
                    channel,
                    twin,
                    left,
                    dict(values),
                    failures=failures,
                )
            )
    return rows


@dataclass(frozen=True)
class Rule:
    """A meaning for every row that matches, with what proves it and what to do about it.

    `pattern` is searched in `twin|layer.dimension.name:item|direction`, so a rule can
    speak for one twin, one layer or one direction. `when` narrows it by the values.
    """

    pattern: str
    klass: str
    title: str
    why: str
    fix: str = ""
    proof: tuple[str, ...] = ()
    when: Callable[[Row], bool] | None = None


@dataclass
class Finding:
    title: str
    klass: str
    why: str
    fix: str
    proof: tuple[str, ...] = ()
    rows: list[Row] = field(default_factory=list)
    evidence: list[str] = field(default_factory=list)

    def to_json(self) -> dict[str, Any]:
        layers = Counter(row.layer for row in self.rows)
        return {
            "title": self.title,
            "class": self.klass,
            "why": self.why,
            "fix": self.fix,
            "rows": len(self.rows),
            "layers": dict(sorted(layers.items(), key=lambda pair: int(pair[0][1:]))),
            "channels": sorted({row.channel for row in self.rows}),
            "twins": sorted({row.twin for row in self.rows}),
            "keys": sorted({row.key for row in self.rows})[:40],
            "examples": [asdict(row) for row in self.rows[:3]],
            "evidence": self.evidence,
        }


def miss_of(row: dict[str, Any]) -> str:
    """A ground-truth miss without its ids: which fact, and by how much if it is a number."""
    fact = str(row["fact"]).rsplit(".", 1)[-1]
    left, right = row.get("expected"), row.get("observed")
    if isinstance(left, int) and isinstance(right, int):
        return f"{fact} off by {left - right}"
    return fact


def load(directory: Path) -> list[dict[str, Any]]:
    """Every case of a comparison. A fact ground truth missed is a value like any other."""
    cases = [read_case(path) for path in sorted((directory / "cases").glob("*.json"))]
    for item in cases:
        missed = item.get("ground_truth_mismatches") or []
        item["layers"].setdefault("L6", {})["truth"] = {"facts_missed": len(missed)}
        item["truth_misses"] = [miss_of(row) for row in missed]
    return cases


def rows_of(cases: list[dict[str, Any]]) -> list[Row]:
    """Each twin against the real runs of its own scenario and channel."""
    rows: list[Row] = []
    mocks = [item for item in cases if item["case"]["kind"] == "mock"]
    for mock in mocks:
        case = mock["case"]
        real = [
            item
            for item in cases
            if item["case"]["kind"] == "real"
            and item["case"]["scenario"] == case["scenario"]
            and item["case"]["channel"] == case["channel"]
        ]
        if real:
            rows += compare(mock, real, case["scenario"], case["channel"], case["source"])
    return rows


def classify(rows: list[Row], rules: tuple[Rule, ...]) -> tuple[list[Finding], list[Row]]:
    """Group rows by the first rule that explains them; the rest stay unclassified.

    A failed check is explained by a rule about that failure or not at all: the broad rules
    of the harmless classes pass it by, so a new bug in their scenarios stays unclassified.
    """
    compiled = [(re.compile(rule.pattern), rule) for rule in rules]
    findings: dict[str, Finding] = {}
    rest: list[Row] = []
    for row in rows:
        for pattern, rule in compiled:
            if rule.klass in HARMLESS and carries_failure(row):
                continue
            if pattern.search(row.subject) and (rule.when is None or rule.when(row)):
                finding = findings.setdefault(
                    rule.title, Finding(rule.title, rule.klass, rule.why, rule.fix, rule.proof)
                )
                finding.rows.append(row)
                break
        else:
            rest.append(row)
    return sorted(findings.values(), key=lambda item: CLASSES.index(item.klass)), rest
