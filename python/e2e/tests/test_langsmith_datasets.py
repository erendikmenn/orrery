"""Datasets and examples through the Python langsmith SDK
(docs/contracts/langsmith-compat.md section 7, contract tests 5, 10, 11):

- datasets created, read, listed, versioned, tagged and deleted; examples
  created, updated, read and deleted through the multipart endpoints, and
  read back as of a version (a time or a tag);
- example attachments read back byte for byte through ``read_example``
  and ``list_examples`` from an orrery that requires API keys, and a
  tampered or expired attachment URL refused with 403;
- a NUL character in example inputs (kept) and metadata (U+FFFD);
- ``create_example_from_run``;
- the legacy JSON endpoints, which a client whose ``/info`` failed uses for
  the rest of its life;
- the pytest plugin's deterministic uuid5 example ids, created by racing
  workers: one create wins, the others get 409 and read the winner's.
"""

from __future__ import annotations

import atexit
import base64
import concurrent.futures
import datetime
import hashlib
import hmac
import json
import urllib.error
import urllib.request
import uuid
from typing import Any

import pytest
import requests
from langsmith import Client, schemas, traceable, tracing_context
from langsmith import env as ls_env
from langsmith.testing import _internal as plugin
from langsmith.utils import LangSmithAuthError, LangSmithConflictError, LangSmithNotFoundError

from orrery_e2e import api
from orrery_e2e import langsmith as ls

pytestmark = [
    pytest.mark.e2e,
    pytest.mark.filterwarnings("ignore::DeprecationWarning"),
]


def _unique(prefix: str) -> str:
    return ls.unique_project(prefix)


def _split_of(example: schemas.Example) -> list[str]:
    return list((example.metadata or {}).get("dataset_split") or [])


def test_datasets_and_examples_round_trip_through_multipart(orrery_endpoint: str) -> None:
    client = ls.client(orrery_endpoint)
    assert (client.info.instance_flags or {}).get("dataset_examples_multipart_enabled")
    name = _unique("dataset")
    dataset = client.create_dataset(name, description="qa pairs", metadata={"team": "a"})
    assert dataset.name == name
    assert dataset.metadata is not None
    assert dataset.metadata["team"] == "a"
    assert client.has_dataset(dataset_name=name)
    assert not client.has_dataset(dataset_name=_unique("missing"))
    assert client.read_dataset(dataset_id=dataset.id).id == dataset.id
    with pytest.raises(LangSmithConflictError):
        client.create_dataset(name)

    # Version 1: two examples, one with outputs, splits and metadata.
    created = client.create_examples(
        dataset_id=dataset.id,
        examples=[
            {
                "inputs": {"question": "2+2?"},
                "reference_outputs": {"answer": "4"},
                "metadata": {"difficulty": "easy"},
                "split": ["train", "smoke"],
            },
            {"inputs": {"question": "capital of France?"}, "split": "test"},
        ],
    )
    assert created["count"] == 2
    first_id, second_id = (uuid.UUID(str(i)) for i in created["example_ids"])
    v1 = datetime.datetime.fromisoformat(str(created["as_of"]))
    first = client.read_example(first_id)
    assert first.inputs == {"question": "2+2?"}
    assert first.outputs == {"answer": "4"}
    assert first.metadata == {"difficulty": "easy", "dataset_split": ["train", "smoke"]}
    assert first.dataset_id == dataset.id
    assert first.modified_at == v1

    # Versions 2 to 4: an update, a new example, a delete.
    client.update_example(first_id, inputs={"question": "2+2=?"}, split="train")
    third = client.create_example(
        inputs={"question": "1+1?"}, dataset_id=dataset.id, metadata={"n": 3}
    )
    client.delete_example(second_id)

    latest = {e.id: e for e in client.list_examples(dataset_id=dataset.id)}
    assert set(latest) == {first_id, third.id}
    assert latest[first_id].inputs == {"question": "2+2=?"}
    assert _split_of(latest[first_id]) == ["train"]
    assert _split_of(latest[third.id]) == ["base"]
    # As of version 1, both original examples as they were.
    old = {e.id: e for e in client.list_examples(dataset_id=dataset.id, as_of=v1)}
    assert set(old) == {first_id, second_id}
    assert old[first_id].inputs == {"question": "2+2?"}
    assert client.read_example(first_id, as_of=v1).inputs == {"question": "2+2?"}
    assert {e.id for e in client.list_examples(dataset_id=dataset.id, splits=["test"])} == set()
    assert {
        e.id for e in client.list_examples(dataset_id=dataset.id, as_of=v1, splits=["test"])
    } == {second_id}
    assert {e.id for e in client.list_examples(dataset_id=dataset.id, metadata={"n": 3})} == {
        third.id
    }
    by_id = list(client.list_examples(example_ids=[first_id, third.id]))
    assert {e.id for e in by_id} == {first_id, third.id}

    # Versions, tags, and reads by tag.
    versions = list(client.list_dataset_versions(dataset_id=dataset.id))
    assert len(versions) == 4
    assert versions[-1].as_of == v1
    client.update_dataset_tag(dataset_id=dataset.id, as_of=v1, tag="prod")
    tagged = client.read_dataset_version(dataset_id=dataset.id, tag="prod")
    assert tagged.as_of == v1
    assert tagged.tags == ["prod"]
    resolved = client.read_dataset_version(
        dataset_id=dataset.id, as_of=v1 + datetime.timedelta(microseconds=1)
    )
    assert resolved.as_of == v1
    assert {e.id for e in client.list_examples(dataset_id=dataset.id, as_of="prod")} == {
        first_id,
        second_id,
    }
    read = client.read_dataset(dataset_name=name)
    assert read.example_count == 2
    assert read.modified_at == versions[0].as_of

    # Bulk updates and deletes.
    client.update_examples(
        dataset_id=dataset.id,
        updates=[
            {"id": first_id, "outputs": {"answer": "four"}},
            {"id": third.id, "split": "test"},
        ],
    )
    assert client.read_example(first_id).outputs == {"answer": "four"}
    client.delete_examples([first_id, third.id])
    assert list(client.list_examples(dataset_id=dataset.id)) == []
    with pytest.raises(LangSmithNotFoundError):
        client.read_example(first_id)

    # Lists of datasets; a delete frees the name.
    assert dataset.id in {d.id for d in client.list_datasets(dataset_name_contains=name[:-3])}
    assert [d.id for d in client.list_datasets(dataset_ids=[dataset.id])] == [dataset.id]
    client.delete_dataset(dataset_id=dataset.id)
    assert not client.has_dataset(dataset_name=name)
    assert client.create_dataset(name).id != dataset.id


def test_example_values_keep_nul_and_large_inputs(orrery_endpoint: str) -> None:
    client = ls.client(orrery_endpoint)
    dataset = client.create_dataset(_unique("nul"))
    big = "x" * 70_000
    example = client.create_example(
        inputs={"text": "pdf\x00text", "big": big},
        reference_outputs={"ok": True},
        metadata={"source": "ocr\x00page"},
        dataset_id=dataset.id,
    )
    read = client.read_example(example.id)
    assert read.inputs == {"text": "pdf\x00text", "big": big}
    assert read.metadata == {"source": "ocr�page", "dataset_split": ["base"]}
    # The orrery API reads the same example.
    via_api = api.get(orrery_endpoint, f"/datasets/{dataset.id}/examples/{example.id}")
    assert via_api["inputs"]["text"] == "pdf\x00text"
    assert via_api["splits"] == ["base"]


def test_base_is_the_default_split_and_a_read_can_be_written_back(orrery_endpoint: str) -> None:
    client = ls.client(orrery_endpoint)
    dataset = client.create_dataset(_unique("base"))
    defaulted = client.create_example(inputs={"q": 1}, dataset_id=dataset.id)
    named = client.create_example(inputs={"q": 2}, dataset_id=dataset.id, split="base")
    client.create_example(inputs={"q": 3}, dataset_id=dataset.id, split="train")
    assert {e.id for e in client.list_examples(dataset_id=dataset.id, splits=["base"])} == {
        defaulted.id,
        named.id,
    }

    # What a read returns is valid on a write and in a filter.
    read = client.read_example(defaulted.id)
    assert read.metadata == {"dataset_split": ["base"]}
    client.update_example(defaulted.id, metadata={**read.metadata, "k": "v"})
    updated = client.read_example(defaulted.id)
    assert updated.metadata == {"k": "v", "dataset_split": ["base"]}
    assert [
        e.id for e in client.list_examples(dataset_id=dataset.id, metadata=updated.metadata)
    ] == [defaulted.id]
    copy = client.create_dataset(_unique("base-copy"))
    copied = client.create_examples(
        dataset_id=copy.id, examples=[{"inputs": read.inputs, "metadata": read.metadata}]
    )
    assert _split_of(client.read_example(uuid.UUID(str(copied["example_ids"][0])))) == ["base"]


@traceable(name="qa", run_type="chain")
def qa(question: str) -> dict[str, str]:
    return {"answer": question.upper()}


def test_create_example_from_run(orrery_endpoint: str) -> None:
    client = ls.client(orrery_endpoint)
    project = _unique("from-run")
    run_id = uuid.uuid4()
    with tracing_context(enabled=True, client=client, project_name=project):
        qa("why?", langsmith_extra={"run_id": run_id})
    client.flush()
    run = client.read_run(run_id)
    dataset = client.create_dataset(_unique("from-run"))
    example = client.create_example_from_run(run, dataset_id=dataset.id)
    assert example.inputs == {"question": "why?"}
    assert example.outputs == {"answer": "WHY?"}
    # The server-side copy of the orrery API copies the same run.
    written = api.post(
        orrery_endpoint,
        f"/datasets/{dataset.id}/examples/from-runs",
        {"runs": [{"run_id": str(run_id), "trace_id": str(run.trace_id)}]},
    )
    copied = client.read_example(written["example_ids"][0])
    assert copied.inputs == example.inputs
    assert copied.outputs == example.outputs
    assert copied.source_run_id == run_id


class _Unreachable(requests.adapters.HTTPAdapter):
    """A transport that fails every request, as when orrery is restarting."""

    def send(
        self, request: requests.PreparedRequest, *args: Any, **kwargs: Any
    ) -> requests.Response:
        raise requests.ConnectionError("orrery is restarting")


class _Recording(requests.adapters.HTTPAdapter):
    """A transport that records the method and path of what it sends."""

    def __init__(self, base: str) -> None:
        super().__init__()
        self.base = base
        self.sent: list[str] = []

    def send(
        self, request: requests.PreparedRequest, *args: Any, **kwargs: Any
    ) -> requests.Response:
        path = (request.url or "").removeprefix(self.base).split("?")[0]
        self.sent.append(f"{request.method} {path}")
        return super().send(request, *args, **kwargs)


def test_a_client_whose_info_failed_uses_the_legacy_json_endpoints(orrery_endpoint: str) -> None:
    # The transports are mounted before the client exists: its tracing
    # thread reads GET /info as soon as it starts, and a read that got
    # through first would cache the real flags. The client then mounts its
    # own transport for http://; the longest prefix wins, so only GET /info
    # fails.
    base = ls.langsmith_url(orrery_endpoint)
    session = requests.Session()
    session.mount(f"{base}/info", _Unreachable())
    recording = _Recording(base)
    for prefix in ("/examples", "/v1/platform"):
        session.mount(f"{base}{prefix}", recording)
    client = Client(api_url=base, api_key=None, session=session, auto_batch_tracing=False)
    # The failure is cached for the client's life: no multipart flag.
    assert not (client.info.instance_flags or {}).get("dataset_examples_multipart_enabled")
    dataset = client.create_dataset(_unique("legacy"))

    single = client.create_example(
        inputs={"q": "legacy\x00one"},
        reference_outputs={"a": 1},
        dataset_id=dataset.id,
        split="train",
        metadata={"m": 1},
    )
    assert single.inputs == {"q": "legacy\x00one"}
    assert single.metadata == {"m": 1, "dataset_split": ["train"]}
    bulk = client.create_examples(
        dataset_id=dataset.id,
        examples=[
            {"inputs": {"q": "two"}},
            {"inputs": {"q": "three"}, "reference_outputs": {"a": 3}},
        ],
    )
    assert bulk["count"] == 2
    client.update_example(single.id, outputs={"a": "one"}, dataset_id=dataset.id)
    client.update_examples(
        dataset_id=dataset.id,
        updates=[{"id": uuid.UUID(str(bulk["example_ids"][0])), "metadata": {"bulk": True}}],
    )
    with pytest.raises(LangSmithConflictError):
        client.create_example(inputs={"q": "again"}, dataset_id=dataset.id, example_id=single.id)

    # Every write went to the legacy endpoints, none through multipart.
    writes = [sent for sent in recording.sent if not sent.startswith("GET")]
    assert writes == [
        "POST /examples",
        "POST /examples/bulk",
        f"PATCH /examples/{single.id}",
        "PATCH /examples/bulk",
        "POST /examples",
    ], recording.sent

    # A multipart client reads what the legacy one wrote, version by version.
    reader = ls.client(orrery_endpoint)
    examples = {e.id: e for e in reader.list_examples(dataset_id=dataset.id)}
    assert len(examples) == 3
    assert examples[single.id].outputs == {"a": "one"}
    assert examples[uuid.UUID(str(bulk["example_ids"][0]))].metadata == {
        "bulk": True,
        "dataset_split": ["base"],
    }
    assert len(list(reader.list_dataset_versions(dataset_id=dataset.id))) == 4


def test_racing_pytest_workers_create_one_example(orrery_endpoint: str) -> None:
    client = ls.client(orrery_endpoint)
    dataset = client.create_dataset(_unique("pytest-race"))
    experiment = client.create_project(_unique("pytest-race"), reference_dataset_id=dataset.id)
    suite = plugin._LangSmithTestSuite(client, experiment, dataset)
    inputs, outputs = {"x": 1}, {"y": 2}
    example_id = plugin._get_example_id(str(dataset.id), inputs, outputs)

    # Eight workers sync the same example at once, as pytest-xdist does.
    def sync() -> None:
        suite.sync_example(
            example_id, inputs=inputs, outputs=outputs, metadata={"k": "v"}, split="train"
        )

    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        for future in [pool.submit(sync) for _ in range(8)]:
            future.result()
    examples = list(client.list_examples(dataset_id=dataset.id))
    assert [e.id for e in examples] == [example_id]
    assert examples[0].inputs == inputs
    assert _split_of(examples[0]) == ["train"]

    # The raw race: concurrent creates of one uuid5 id, one wins.
    racing_id = plugin._get_example_id(str(dataset.id), {"x": 2}, None)

    def create() -> str:
        try:
            client.create_example(inputs={"x": 2}, dataset_id=dataset.id, example_id=racing_id)
            return "created"
        except LangSmithConflictError:
            return "conflict"

    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        outcomes = list(pool.map(lambda _: create(), range(8)))
    assert outcomes.count("created") == 1
    assert outcomes.count("conflict") == 7

    # The suite's end tags the dataset version it ran on.
    plugin._end_tests(suite)
    atexit.unregister(plugin._end_tests)
    assert suite.get_dataset_version() is not None
    tagged = [v for v in client.list_dataset_versions(dataset_id=dataset.id) if v.tags]
    git = ls_env.get_git_info() or {}
    if git.get("branch"):
        assert any(f"git:branch:{git['branch']}" in v.tags for v in tagged), tagged


def _resign(token: str, change: dict[str, Any], signing_key: str) -> str:
    payload, _ = token.split(".")
    padded = payload + "=" * (-len(payload) % 4)
    fields = json.loads(base64.urlsafe_b64decode(padded))
    changed = base64.urlsafe_b64encode(json.dumps({**fields, **change}).encode()).rstrip(b"=")
    signature = hmac.new(base64.b64decode(signing_key), changed, hashlib.sha256).digest()
    return f"{changed.decode()}.{base64.urlsafe_b64encode(signature).rstrip(b'=').decode()}"


def _status(url: str) -> int:
    try:
        with urllib.request.urlopen(url, timeout=10) as response:
            return int(response.status)
    except urllib.error.HTTPError as error:
        return int(error.code)


def test_example_attachments_read_back_with_authentication(
    auth_orrery: tuple[str, str, str],
) -> None:
    endpoint, key, signing_key = auth_orrery
    client = Client(api_url=ls.langsmith_url(endpoint), api_key=key)
    anonymous = Client(api_url=ls.langsmith_url(endpoint), api_key=None)
    with pytest.raises(LangSmithAuthError):
        anonymous.create_dataset(_unique("denied"))
    dataset = client.create_dataset(_unique("attachments"))
    data = bytes((i * 31 + 7) % 256 for i in range(70_000))
    created = client.create_examples(
        dataset_id=dataset.id,
        examples=[
            {
                "inputs": {"q": "describe"},
                "attachments": {"scan": ("image/png", data), "notes.txt": ("text/plain", b"hi")},
            }
        ],
    )
    example_id = uuid.UUID(str(created["example_ids"][0]))

    example = client.read_example(example_id)
    assert example.attachments is not None
    assert example.attachments["scan"]["reader"].read() == data
    assert example.attachments["scan"]["mime_type"] == "image/png"
    assert example.attachments["notes.txt"]["reader"].read() == b"hi"
    listed = list(client.list_examples(dataset_id=dataset.id, include_attachments=True))
    assert listed[0].attachments is not None
    assert listed[0].attachments["scan"]["reader"].read() == data
    # Without include_attachments, a list downloads nothing.
    assert not next(iter(client.list_examples(dataset_id=dataset.id))).attachments

    url = example.attachments["scan"]["presigned_url"]
    assert url.startswith(f"{endpoint}/langsmith/attachments/")
    assert _status(url) == 200
    token = url.rsplit("/", 1)[1]
    expired = url.replace(token, _resign(token, {"e": 1_000_000}, signing_key))
    assert _status(expired) == 403
    flipped = "A" if token[-1] != "A" else "B"
    assert _status(url[:-1] + flipped) == 403

    # An update renames one attachment and drops the other.
    client.update_examples(
        dataset_id=dataset.id,
        updates=[
            {
                "id": example_id,
                "attachments_operations": {"rename": {"scan": "scan-v2"}, "retain": []},
            }
        ],
    )
    renamed = client.read_example(example_id)
    assert renamed.attachments is not None
    assert set(renamed.attachments) == {"scan-v2"}
    assert renamed.attachments["scan-v2"]["reader"].read() == data
