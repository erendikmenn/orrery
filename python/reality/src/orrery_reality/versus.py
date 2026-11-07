"""One campaign against its replay, job by job and layer by layer.

Both sides hold the same bytes, so whatever differs between them was caused by something
other than the model. Each difference gets one cause from `CAUSES`, a table that came
after the data, as `findings.RULES` did. A difference no cause explains fails the command.

Twins are not the same bytes: they are generated again on the machine that replays, so
their differences are told apart by what generates them, not by what orrery did with them.
"""

import base64
import json
import re
from collections import Counter, defaultdict
from collections.abc import Iterator
from dataclasses import dataclass
from decimal import Decimal
from pathlib import Path
from typing import Any

from orrery_oracle_live.drivers import object_json

from . import corpus, profile, snapshot, tally
from .artifacts import read_case
from .difference import ORDER_ONLY, flatten
from .matrix import COMPARE

PRODUCT = "product fix"
REPLAY = "the replay itself"
RULE = "our rule was wrong"
NEW_FIELD = "the product added a field"
NOT_MEASURED = "the source never measured it"
TWIN = "twin generated again"
UNEXPLAINED = "unexplained"
VERDICT_L9 = "L9.oracle.verdict"
NUMBER = re.compile(rb"-?\d+(?:\.\d+)?(?:[eE][-+]?\d+)?")


@dataclass(frozen=True)
class Cause:
    pattern: str
    cause: str
    why: str
    kinds: tuple[str, ...] = ("real", "mock")


CAUSES: tuple[Cause, ...] = (
    Cause(
        r"^leaf L9\.oracle\.verdict order only$",
        RULE,
        "The source was judged by a rule that took a list's order for a gap. RL-013 fired there "
        "too, so this verdict moved and the answer did not.",
        ("real",),
    ),
    Cause(
        r"^leaf L1\.timing\.median_answer_ms",
        REPLAY,
        "Answer times are this machine's, under this load; the source's were the Mac's.",
    ),
    Cause(
        r"^leaf L(11|12|14|15)\.",
        NOT_MEASURED,
        "campaign-finish never ran on the source, so these have values on one side only.",
    ),
    Cause(
        r"^read /trees/<id>/runs/N/(cycle|identity_conflict|rendered_parent_run_id)$",
        NEW_FIELD,
        "2351563 exposes cycle repairs on the trace read: three fields more on every node.",
    ),
    Cause(
        r"^read /(runs/<id>/native|trees/<id>/runs/N)/attributes/",
        PRODUCT,
        "RL-001 reached OTLP double attributes too, and 0f73114 keeps them. `wire_numbers` "
        "holds each new value to the bytes.",
        ("real",),
    ),
    Cause(
        r"^read /runs/<id>/(native|langsmith)/(.*/)?(total_cost|usage_details/.*|outputs_preview"
        r"|dispatch_to_result_ready_ms)$|^leaf L(3|5|6|7)\.oracle\.verdict"
        r"|^leaf L5\.sizes\.longest_preview",
        PRODUCT,
        "RL-001: the number the source lost digits of. `numbers` holds each new value to the "
        "bytes, and a preview shows the same number.",
        ("real",),
    ),
    Cause(
        r"^read /stats/(totals|buckets/N)/latency_p(50|99)_ms$",
        PRODUCT,
        "d46c7e9 replaced quantileDeterministic with quantilesExactInclusive over a portable "
        "sample, so the last digit of a percentile can differ on the same runs. Two replays of "
        "the same bytes give the same digits, so this is the product and not the replay.",
        ("real",),
    ),
    Cause(
        r"^leaf L10\.oracle\.verdict",
        PRODUCT,
        "A percentile's last digit moved, and the oracle lists those fields as gaps. The "
        "snapshot reads all runs and the oracle root runs too, so a read need not have moved.",
        ("real",),
    ),
    Cause(
        r"^leaf L\d+\.oracle\.verdict|^leaf L5\.sizes\.longest_preview",
        PRODUCT,
        "The verdict of a twin's number spelling: 0f73114 stores what the generator sent.",
        ("mock",),
    ),
    Cause(
        r"^(leaf|read) ",
        TWIN,
        "A twin is generated again here: new ids, new times, this machine's SDK environment.",
        ("mock",),
    ),
)


def _id_free(path: str) -> str:
    """A read path with its run and trace ids and positions taken out."""
    text = re.sub(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", "<id>", path)
    return re.sub(r"/\d+", "/N", text)


def _key(leaf: tuple[str, str, str]) -> str:
    return ".".join(leaf)


def status_of(layer: str, item: dict[str, Any]) -> str:
    read = tally.probe_status if layer in tally.PROBED else tally.oracle_status
    return read(layer, item)


def explain(subject: str, kind: str, causes: tuple[Cause, ...]) -> tuple[str, str]:
    for row in causes:
        if kind in row.kinds and re.search(row.pattern, subject):
            return row.cause, row.why
    return UNEXPLAINED, ""


def subject_of(name: str, new: dict[str, Any]) -> str:
    """What a cause reads: a leaf, and for a verdict at L9 whether only an order failed."""
    failures = [row[0] for row in new["oracle"].get("failures", []) if row[0].startswith("L9 ")]
    only_order = failures and all(ORDER_ONLY in text for text in failures)
    return f"leaf {name} order only" if name == VERDICT_L9 and only_order else "leaf " + name


def case_rows(
    old: dict[str, Any], new: dict[str, Any], causes: tuple[Cause, ...]
) -> dict[str, Any]:
    """What one case held on each side, and why each leaf moved."""
    kind = new["case"]["kind"]
    before, after = flatten(old["layers"]), flatten(new["layers"])
    moved: Counter[tuple[str, str]] = Counter()
    for leaf in sorted(before.keys() | after.keys()):
        if before.get(leaf) != after.get(leaf):
            name = _key(leaf)
            moved[(name, explain(subject_of(name, new), kind, causes)[0])] += 1
    return {
        "layers": {layer: [status_of(layer, old), status_of(layer, new)] for layer in tally.LAYERS},
        "verdict": [old["oracle"]["verdict"], new["oracle"]["verdict"]],
        "failures": [
            [row[0] for row in old["oracle"].get("failures", [])],
            [row[0] for row in new["oracle"].get("failures", [])],
        ],
        "leaves": [
            {"leaf": name, "cause": cause, "count": count}
            for (name, cause), count in sorted(moved.items())
        ],
    }


def state_rows(
    old: dict[str, Any], new: dict[str, Any], kind: str, causes: tuple[Cause, ...]
) -> dict[str, Any]:
    """Every read that differs, with its ids taken out, by cause."""
    plain = {key: value for key, value in new.items() if key not in ("listed", "details_read")}
    grouped: Counter[tuple[str, str]] = Counter()
    for path in snapshot.differences(old, plain):
        name = _id_free(path)
        grouped[(name, explain("read " + name, kind, causes)[0])] += 1
    return {
        "reads": [
            {"path": path, "cause": cause, "count": count}
            for (path, cause), count in sorted(grouped.items())
        ],
    }


def moved_numbers(old: Any, new: Any) -> Iterator[tuple[float, float]]:
    """Pairs of floats at one place in two reads that do not agree."""
    if isinstance(old, dict) and isinstance(new, dict):
        for key in old.keys() & new.keys():
            yield from moved_numbers(old[key], new[key])
    elif isinstance(old, list) and isinstance(new, list):
        for left, right in zip(old, new, strict=False):
            yield from moved_numbers(left, right)
    elif isinstance(old, float) and isinstance(new, float) and old != new:
        yield old, new


def wire_values(ledger: Path) -> set[float]:
    """Every number a ledger's bytes state, whichever way a producer spelled it."""
    found: set[float] = set()
    for sent in profile.sends(ledger):
        if str(sent.row["protocol"]).startswith("otlp"):
            for op in sent.operations:
                for item, _ in profile.walk(dict(op.fields)):
                    if isinstance(item, Decimal | float):
                        found.add(float(item))
        else:
            body = base64.b64decode(str(sent.row["body_b64"]))
            encoding = object_json(sent.row["headers"]).get("content-encoding")
            plain = corpus.decompress(body, str(encoding) if encoding else None)
            found.update(float(token) for token in NUMBER.findall(plain))
    return found


def wire_numbers(old: dict[str, Any], new: dict[str, Any], ledger: Path) -> dict[str, Any]:
    """Numbers that read differently, each held to what the bytes say."""
    moved = list(moved_numbers(old["runs"], new["runs"]))
    sent = wire_values(ledger) if moved else set()
    return {
        "moved": len(moved),
        "source_value_on_the_wire": sum(left in sent for left, _ in moved),
        "new_value_on_the_wire": sum(right in sent for _, right in moved),
    }


def compare(source: str, tag: str, causes: tuple[Cause, ...] = CAUSES) -> dict[str, Any]:
    """Every case the two campaigns have, then what only one of them has."""
    old_home, new_home = COMPARE / source, COMPARE / tag
    rows: dict[str, Any] = {}
    only_new: list[str] = []
    new_cases = sorted((new_home / "cases").glob("*.json"))
    for path in new_cases:
        label = path.stem
        new = read_case(path)
        origin = old_home / "cases" / path.name
        if not origin.exists():
            only_new.append(label)
            continue
        old = read_case(origin)
        kind = new["case"]["kind"]
        row = {
            "kind": kind,
            "scenario": new["case"]["scenario"],
            "source": new["case"]["source"],
            "repeat": new["case"]["repeat"],
            "channel": new["case"]["channel"],
            **case_rows(old, new, causes),
        }
        states = [
            json.loads((home / "states" / f"{label}.json").read_text(encoding="utf-8"))
            for home in (old_home, new_home)
        ]
        row.update(state_rows(states[0], states[1], kind, causes))
        if kind == "real":
            row["numbers"] = wire_numbers(states[0], states[1], Path(new["case"]["ledger"]))
        rows[label] = row
    only_old = sorted(
        path.stem
        for path in (old_home / "cases").glob("*.json")
        if not (new_home / "cases" / path.name).exists()
    )
    return {
        "source": source,
        "tag": tag,
        "cases_compared": len(rows),
        "only_in_source": only_old,
        "only_in_replay": only_new,
        "rows": rows,
        "totals": totals(rows),
    }


def totals(rows: dict[str, Any]) -> dict[str, Any]:
    """The whole comparison in the shape a report shows it."""
    layers: dict[str, Counter[str]] = defaultdict(Counter)
    changed: dict[tuple[str, str], Counter[str]] = defaultdict(Counter)
    causes: Counter[str] = Counter()
    numbers: Counter[str] = Counter()
    keys: dict[str, Counter[str]] = defaultdict(Counter)
    for row in rows.values():
        kind = row["kind"]
        for layer, (old, new) in row["layers"].items():
            layers[f"{kind} {layer}"]["same" if old == new else f"{old} -> {new}"] += 1
        for item in row["leaves"]:
            causes[item["cause"]] += item["count"]
            keys[item["cause"]][item["leaf"]] += item["count"]
        for item in row["reads"]:
            causes[item["cause"]] += item["count"]
            keys[item["cause"]][item["path"]] += item["count"]
        numbers.update(row.get("numbers", {}))
        changed[(kind, row["channel"])]["cases"] += 1
        changed[(kind, row["channel"])]["verdict moved"] += row["verdict"][0] != row["verdict"][1]
        changed[(kind, row["channel"])]["failing before"] += bool(row["failures"][0])
        changed[(kind, row["channel"])]["failing after"] += bool(row["failures"][1])
    return {
        "layers": {key: dict(value) for key, value in sorted(layers.items())},
        "by_channel": {f"{a} {b}": dict(value) for (a, b), value in sorted(changed.items())},
        "by_cause": dict(causes),
        "numbers": dict(numbers),
        "keys": {cause: dict(value.most_common(60)) for cause, value in keys.items()},
    }


def write(result: dict[str, Any]) -> Path:
    path: Path = COMPARE / result["tag"] / f"versus-{result['source']}.json"
    path.write_text(json.dumps(result, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    return path
