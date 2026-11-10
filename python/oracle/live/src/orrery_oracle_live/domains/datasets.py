"""DatasetMachine: cross-surface writes and complete revision-history assertions."""

from typing import Any
from urllib.parse import quote
from uuid import UUID

from orrery_oracle.model.datasets import DatasetModel, attachments, splits
from orrery_oracle.model.events import timestamp_us

from .common import Context, compact


class DatasetMachine:
    name = "dataset"
    spec = "data-model.md#11-datasets-examples-and-experiments"

    def __init__(self, context: Context):
        self.c = context
        self.model = DatasetModel()
        self.dataset = ""
        self.blobs: dict[str, dict[str, bytes]] = {}
        self.versions: list[str] = []

    def setup(self) -> None:
        self.c.setup(self.name)
        self.dataset = self.c.request(
            "POST", "/langsmith/datasets", {"name": "oracle", "data_type": "kv"}
        )["id"]

    def step(self, action: dict[str, Any]) -> None:
        c, model = self.c, self.model
        identity = str(UUID(int=(c.seed << 32) + action["slot"] + 1))
        mode = action["mode"]
        native = f"/api/v1/datasets/{self.dataset}/examples"
        live = identity in model.read()
        payload: dict[str, Any] = {
            "inputs": {"value": action["value"]},
            "outputs": {"answer": action["value"]},
            "metadata": {"tag": action["value"]},
            "splits": splits(action["splits"]),
        }
        if mode == "tag" and self.versions:
            index = action["slot"] % len(self.versions)
            c.request(
                "PUT",
                f"/langsmith/datasets/{self.dataset}/tags",
                {"tag": "snapshot", "as_of": self.versions[index]},
            )
            model.tags["snapshot"] = index + 1
            c.hit("historical-tag")
        elif mode == "duplicate" and live:
            c.request("POST", native, {"examples": [{"id": identity, **payload}]}, status=409)
            c.hit("duplicate-rejected")
        else:
            op = "create" if not live else "delete" if mode == "delete" else "update"
            if op == "delete":
                c.request("DELETE", f"{native}/{identity}", status=204)
                self.blobs.pop(identity, None)
            elif mode == "attachment":
                old = self.blobs.get(identity, {})
                operations: dict[str, Any] | None = (
                    {"rename": {"note.txt": "old.txt"}} if "note.txt" in old else None
                )
                uploaded = {"note.txt": str(action["value"]).encode()}
                expected_blobs = attachments(old, uploaded, operations)
                files: list[Any] = [
                    (
                        identity,
                        (
                            None,
                            compact({"split": payload["splits"], "metadata": payload["metadata"]}),
                            "application/json",
                        ),
                    ),
                    (identity + ".inputs", (None, compact(payload["inputs"]), "application/json")),
                    (
                        identity + ".outputs",
                        (None, compact(payload["outputs"]), "application/json"),
                    ),
                ]
                if operations:
                    files.append(
                        (
                            identity + ".attachments_operations",
                            (None, compact(operations), "application/json"),
                        )
                    )
                files.append(
                    (
                        identity + ".attachment.note.txt",
                        ("note.txt", uploaded["note.txt"], "text/plain"),
                    )
                )
                c.request(
                    "POST" if op == "create" else "PATCH",
                    f"/langsmith/v1/platform/datasets/{self.dataset}/examples",
                    files=files,
                )
                self.blobs[identity] = expected_blobs
                c.hit("attachment-upload-rename")
            elif action["ls"]:
                fields = {k: v for k, v in payload.items() if k != "splits"}
                fields["split"] = payload["splits"]
                c.request(
                    "POST" if op == "create" else "PATCH",
                    "/langsmith/examples" if op == "create" else "/langsmith/examples/" + identity,
                    {"id": identity, "dataset_id": self.dataset, **fields},
                )
                c.hit("legacy-" + op)
            else:
                c.request(
                    "POST" if op == "create" else "PATCH",
                    native if op == "create" else native + "/" + identity,
                    {"examples": [{"id": identity, **payload}]} if op == "create" else payload,
                    status=201 if op == "create" else 200,
                    headers={"Content-Type": "application/merge-patch+json"}
                    if op == "update"
                    else None,
                )
                c.hit("native-" + op)
            versions = c.request("GET", f"/langsmith/datasets/{self.dataset}/versions")
            newest = versions[0]["as_of"]
            c.check("one dataset version per accepted write", len(model.snapshots), len(versions))
            if op != "delete":
                observed = c.request("GET", "/langsmith/examples/" + identity)
                payload["created_at"] = observed["created_at"]
            model.write(op, identity, payload, timestamp_us(newest))
            self.versions.append(newest)
        self.verify()

    def verify(self) -> None:
        c, model = self.c, self.model
        actual = c.request("GET", "/langsmith/datasets/" + self.dataset)
        c.check("dataset latest count", len(model.read()), actual["example_count"])
        versions = c.request("GET", f"/langsmith/datasets/{self.dataset}/versions")
        c.check("dataset versions unchanged on rejection", len(model.snapshots) - 1, len(versions))
        for index, stamp in enumerate(self.versions):
            expected = model.read(index + 1)
            for query in (f"version={index + 1}", "as_of=" + quote(stamp)):
                actual = c.request("GET", f"/api/v1/datasets/{self.dataset}/examples?{query}")
                c.check(
                    "historical example membership",
                    sorted(expected),
                    sorted(x["id"] for x in actual["items"]),
                )
                for row in actual["items"]:
                    fields = ("inputs", "outputs", "metadata", "splits")
                    c.check(
                        "historical revision values",
                        {k: expected[row["id"]][k] for k in fields},
                        {k: row[k] for k in fields},
                    )
        if "snapshot" in model.tags:
            rows = c.request("GET", f"/langsmith/examples?dataset={self.dataset}&as_of=snapshot")
            c.check(
                "tag snapshot membership",
                sorted(model.read("snapshot")),
                sorted(r["id"] for r in rows),
                7,
            )
        rows = c.request("GET", f"/langsmith/examples?dataset={self.dataset}")
        c.check("latest SDK membership", sorted(model.read()), sorted(r["id"] for r in rows), 7)
        for row in rows:
            c.check(
                "SDK splits", model.read()[row["id"]]["splits"], row["metadata"]["dataset_split"], 7
            )
        for identity, blobs in self.blobs.items():
            example = c.request("GET", "/langsmith/examples/" + identity)
            c.check(
                "attachment names",
                sorted("attachment." + name for name in blobs),
                sorted(example["attachment_urls"]),
                4,
            )
            for name, payload in blobs.items():
                response = c.client.get(
                    example["attachment_urls"]["attachment." + name]["presigned_url"]
                )
                c.check("attachment download status", 200, response.status_code, 4)
                c.check("attachment bytes", payload.hex(), response.content.hex(), 4)

    @staticmethod
    def plan(c: Context, steps: int) -> list[dict[str, Any]]:
        return [
            {
                "mode": c.random.choice(["write", "delete", "duplicate", "attachment", "tag"]),
                "ls": bool(c.random.getrandbits(1)),
                "slot": c.random.randrange(3),
                "value": c.random.choice([0, 1, "İ😀", "changed"]),
                "splits": c.random.choice(
                    [["train"], ["test", "train", "test"], ["İ😀"], ["base"], ["train", "base"]]
                ),
            }
            for _ in range(steps)
        ]
