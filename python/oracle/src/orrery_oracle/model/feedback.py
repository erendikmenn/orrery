"""Feedback reference state from data-model 10 and compatibility 6."""

from collections import Counter
from copy import deepcopy
from dataclasses import dataclass, field
from decimal import Decimal

from .canonical import Json, dumps


def fits(config: dict[str, Json], score: Json, value: Json) -> bool:
    """Spec: data-model.md#10-feedback"""
    kind = config["type"]
    if kind == "continuous" and score is not None:
        if not isinstance(score, int | float | Decimal):
            return False
        low, high = config.get("min"), config.get("max")
        return (low is None or float(score) >= float(str(low))) and (
            high is None or float(score) <= float(str(high))
        )
    if kind == "categorical":
        categories = config.get("categories", [])
        assert isinstance(categories, list)
        points = [c for c in categories if isinstance(c, dict)]
        return (score is None or any(score == c["value"] for c in points)) and (
            value is None
            or any(
                (isinstance(value, str) and value == c.get("label"))
                or (
                    isinstance(value, int | float | Decimal)
                    and not isinstance(value, bool)
                    and value == c["value"]
                )
                for c in points
            )
        )
    return True


@dataclass
class FeedbackModel:
    """Spec: data-model.md#10-feedback"""

    rows: dict[str, dict[str, Json]] = field(default_factory=dict)
    configs: dict[str, dict[str, Json]] = field(default_factory=dict)
    deleted: set[str] = field(default_factory=set)

    def create(self, body: dict[str, Json], *, created_at: str) -> dict[str, Json]:
        """Input already carries the independently resolved first-write filing (C2).

        Spec: data-model.md#10-feedback
        """
        key, identity = str(body["key"]), str(body["id"])
        config = body.get("feedback_config")
        previous = self.configs.get(key)
        if isinstance(config, dict) and previous is not None and config != previous:
            raise ValueError("feedback_config")
        active = previous or (config if isinstance(config, dict) else None)
        if active and not fits(active, body.get("score"), body.get("value")):
            raise ValueError("score/value")
        row: dict[str, Json] = {k: None for k in ("score", "value", "comment", "correction")}
        row.update(deepcopy(body))
        row["created_at"] = created_at
        if identity in self.rows:
            for key_ in ("run_id", "target", "project_id", "run_start_time", "created_at"):
                if key_ in self.rows[identity]:
                    row[key_] = self.rows[identity][key_]
        if isinstance(config, dict) and previous is None:
            self.configs[key] = deepcopy(config)
        self.rows[identity] = row
        self.deleted.discard(identity)
        return deepcopy(row)

    def update(self, identity: str, patch: dict[str, Json]) -> None:
        """Spec: langsmith-compat.md#6-feedback-p1"""
        if identity not in self.rows or identity in self.deleted:
            raise KeyError(identity)
        row = {**self.rows[identity], **deepcopy(patch)}
        config = self.configs.get(str(row["key"]))
        if (
            config
            and {"score", "value"} & patch.keys()
            and not fits(config, row["score"], row["value"])
        ):
            raise ValueError("score/value")
        self.rows[identity] = row

    def delete(self, identity: str) -> None:
        """Spec: data-model.md#10-feedback"""
        if identity not in self.rows or identity in self.deleted:
            raise KeyError(identity)
        self.deleted.add(identity)

    def live(self) -> list[dict[str, Json]]:
        """Spec: data-model.md#10-feedback"""
        return [deepcopy(row) for key, row in self.rows.items() if key not in self.deleted]


def feedback_stats(rows: list[dict[str, Json]]) -> dict[str, Json]:
    """Spec: data-model.md#10-feedback"""
    groups: dict[str, list[dict[str, Json]]] = {}
    for row in rows:
        groups.setdefault(str(row["key"]), []).append(row)
    result: dict[str, Json] = {}
    for key in sorted(groups, key=lambda k: (-len(groups[k]), k))[:100]:
        entries = groups[key]
        scores = [
            float(str(int(r["score"]) if isinstance(r["score"], bool) else r["score"]))
            for r in entries
            if r.get("score") is not None
        ]
        labels: Counter[str] = Counter()
        for row in entries:
            value = row.get("value")
            if value is not None:
                label = value if isinstance(value, str) else dumps(value)
                if len(label.encode()) <= 256:
                    labels[label] += 1
        result[key] = {
            "n": len(entries),
            "avg": sum(scores) / len(scores) if scores else None,
            "values": {
                label: labels[label] for label in sorted(labels, key=lambda x: (-labels[x], x))[:20]
            },
            "errors": sum(
                bool(r.get("is_error"))
                or (isinstance(extra := r.get("extra"), dict) and extra.get("error") is True)
                for r in entries
            ),
            "comments": sum(bool(r.get("comment")) for r in entries),
        }
    return result
