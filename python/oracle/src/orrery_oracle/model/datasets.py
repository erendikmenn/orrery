"""Immutable example revisions; observations supply only validated server times."""

from copy import deepcopy
from dataclasses import dataclass, field

from .canonical import Json


def splits(value: Json) -> list[str]:
    """Validates a named list of splits, so `[]` is refused here on either surface.

    Spec: data-model.md#11-datasets-examples-and-experiments
    """
    if value is None:
        return []
    names = [value] if isinstance(value, str) else value
    if not isinstance(names, list):
        raise ValueError("split count")
    result = []
    for name in names:
        if (
            not isinstance(name, str)
            or not 1 <= len(name.encode()) <= 256
            or any(ord(c) < 32 or 127 <= ord(c) <= 159 for c in name)
        ):
            raise ValueError("split name")
        if name not in result:
            result.append(name)
    if not 1 <= len(result) <= 64:
        raise ValueError("split count")
    return result


def attachments(
    old: dict[str, bytes], uploaded: dict[str, bytes], operations: dict[str, Json] | None = None
) -> dict[str, bytes]:
    """Spec: data-model.md#11-datasets-examples-and-experiments"""
    result = dict(old) if operations is None else {}
    if operations is not None:
        retain, rename = operations.get("retain", []), operations.get("rename", {})
        assert isinstance(retain, list)
        assert isinstance(rename, dict)
        for source, target in [
            *((str(x), str(x)) for x in retain),
            *((k, str(v)) for k, v in rename.items()),
        ]:
            if source not in old or target in result:
                raise ValueError("attachment operation")
            result[target] = old[source]
    result.update(uploaded)
    if len(result) > 100:
        raise ValueError("attachment count")
    return result


@dataclass
class DatasetModel:
    """Spec: data-model.md#11-datasets-examples-and-experiments"""

    snapshots: list[dict[str, dict[str, Json]]] = field(default_factory=lambda: [{}])
    times: list[int] = field(default_factory=lambda: [-1])
    tags: dict[str, int] = field(default_factory=dict)
    created: dict[str, Json] = field(default_factory=dict)

    def write(self, action: str, identity: str, fields: dict[str, Json], at_us: int) -> None:
        """Spec: data-model.md#11-datasets-examples-and-experiments"""
        current = deepcopy(self.snapshots[-1])
        if action == "create" and identity in current:
            raise FileExistsError(identity)
        if action != "create" and identity not in current:
            raise KeyError(identity)
        if at_us % 1000 or at_us < self.times[-1] + 1000:
            raise ValueError("version timestamp must increase by at least 1 ms")
        if action == "delete":
            del current[identity]
        else:
            row = current.get(identity, {"id": identity, "outputs": None, "metadata": {}})
            row.update({k: deepcopy(v) for k, v in fields.items() if v is not None})
            self.created.setdefault(identity, fields.get("created_at"))
            row["created_at"] = self.created[identity]
            current[identity] = row
        self.snapshots.append(current)
        self.times.append(at_us)

    def version_at(self, at_us: int) -> int:
        """Spec: data-model.md#11-datasets-examples-and-experiments"""
        return max((i for i, stamp in enumerate(self.times) if stamp <= at_us), default=0)

    def read(self, version: int | str | None = None) -> dict[str, dict[str, Json]]:
        """Spec: data-model.md#11-datasets-examples-and-experiments"""
        index = self.tags[version] if isinstance(version, str) else version
        return deepcopy(self.snapshots[-1 if index is None else index])
