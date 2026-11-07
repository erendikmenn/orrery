"""Reservation and review state based on ADR 0018 and the annotation contract.

Each item accepts one submission: a completed or skipped one answers 409 (OpenAPI
submitAnnotationQueueItem), whatever the repeat says.
"""

from dataclasses import dataclass, field


@dataclass
class AnnotationModel:
    """Spec: langsmith-compat.md#10-annotation-queues-p1"""

    states: dict[str, str] = field(default_factory=dict)
    reservations: dict[str, tuple[str, float]] = field(default_factory=dict)

    def reserve(self, reviewer: str, now: float, lifetime: int) -> str | None:
        """Spec: langsmith-compat.md#10-annotation-queues-p1"""
        held = [
            key
            for key, (owner, until) in self.reservations.items()
            if owner == reviewer and until > now and self.states[key] == "pending"
        ]
        available = [
            key
            for key, status in self.states.items()
            if status == "pending" and self.reservations.get(key, ("", 0))[1] <= now
        ]
        selected = next(iter(held or available), None)
        if selected is not None:
            self.reservations[selected] = (reviewer, now + lifetime)
        return selected

    def submit(self, item: str, reviewer: str, status: str, now: float) -> int:
        """Spec: langsmith-compat.md#10-annotation-queues-p1"""
        owner, until = self.reservations.get(item, ("", 0))
        if self.states.get(item, "pending") != "pending" or (owner != reviewer and until > now):
            return 409
        self.states[item] = status
        self.reservations.pop(item, None)
        return 200

    def counts(self, now: float) -> dict[str, int]:
        """Spec: langsmith-compat.md#10-annotation-queues-p1"""
        result = {
            status: sum(value == status for value in self.states.values())
            for status in ("pending", "completed", "skipped")
        }
        result["reserved"] = sum(
            until > now and self.states[key] == "pending"
            for key, (_, until) in self.reservations.items()
        )
        return result
