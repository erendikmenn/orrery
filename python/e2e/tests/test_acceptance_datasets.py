"""B-2 dataset schemas, transformations, SDK example defaults and read limits."""

from __future__ import annotations

from contextlib import closing

import httpx
import pytest
from langsmith import schemas

from orrery_e2e import langsmith as ls

pytestmark = pytest.mark.e2e


@pytest.mark.parametrize(
    "data_type", [schemas.DataType.kv, schemas.DataType.llm, schemas.DataType.chat]
)
def test_acceptance_dataset_schemas_are_metadata(
    orrery_endpoint: str, data_type: schemas.DataType
) -> None:
    """DST-003: schemas and transformations persist without modifying examples."""
    input_schema = {"type": "object", "required": ["absent"]}
    output_schema = {"type": "string"}
    transformations = [
        {"path": ["inputs", "messages"], "transformation_type": "remove_system_messages"}
    ]
    with (
        closing(ls.client(orrery_endpoint)) as client,
        httpx.Client(base_url=orrery_endpoint, timeout=30) as http,
    ):
        dataset = client.create_dataset(
            ls.unique_project("acceptance-schema"),
            data_type=data_type,
            inputs_schema=input_schema,
            outputs_schema=output_schema,
            transformations=transformations,
        )
        assert dataset.inputs_schema == input_schema
        assert dataset.outputs_schema == output_schema
        assert dataset.transformations == transformations
        inputs = {
            "messages": [
                {"role": "system", "content": "keep me"},
                {"role": "user", "content": "tiny"},
            ]
        }
        example = client.create_example(
            inputs=inputs, outputs={"not": "a string"}, dataset_id=dataset.id
        )
        read = client.read_example(example.id)
        assert read.inputs == inputs
        assert read.outputs == {"not": "a string"}
        changed = http.patch(
            f"/langsmith/datasets/{dataset.id}", json={"inputs_schema_definition": {"type": "null"}}
        )
        assert changed.status_code == 200
        assert changed.json()["inputs_schema_definition"] == {"type": "null"}
        assert client.read_example(example.id).inputs == inputs
        again = client.read_dataset(dataset_id=dataset.id)
        assert again.inputs_schema == {"type": "null"}
        assert again.outputs_schema == output_schema
        assert again.transformations == transformations
        assert again.example_count == 1


@pytest.mark.parametrize("outputs", [None, {}])
def test_acceptance_example_defaults_validate_in_sdk(
    orrery_endpoint: str, outputs: dict[str, str] | None
) -> None:
    """DST-028: absent and empty outputs stay distinct; metadata and URLs have defaults."""
    with (
        closing(ls.client(orrery_endpoint)) as client,
        httpx.Client(base_url=orrery_endpoint, timeout=30) as http,
    ):
        dataset = client.create_dataset(ls.unique_project("acceptance-defaults"))
        example = client.create_example(
            inputs={"q": "tiny"}, outputs=outputs, dataset_id=dataset.id
        )
        for read in [client.read_example(example.id), *client.list_examples(dataset_id=dataset.id)]:
            assert read.id == example.id
            assert read.outputs == outputs
            assert read.metadata == {"dataset_split": ["base"]}
        raw = http.get(f"/langsmith/examples/{example.id}")
        assert raw.status_code == 200
        assert raw.json()["attachment_urls"] == {}
        assert raw.json()["outputs"] == outputs
        assert raw.json()["metadata"]["dataset_split"] == ["base"]


@pytest.mark.parametrize("surface", ["datasets", "examples", "versions"])
def test_acceptance_dataset_read_limits(orrery_endpoint: str, surface: str) -> None:
    """LIM-028: dataset/example/version list and offset boundaries over real HTTP."""
    with (
        closing(ls.client(orrery_endpoint)) as client,
        httpx.Client(base_url=orrery_endpoint, timeout=30) as http,
    ):
        dataset = client.create_dataset(ls.unique_project("acceptance-pages"))
        example = client.create_example(inputs={"q": "tiny"}, dataset_id=dataset.id)
        paths = {
            "datasets": "/langsmith/datasets",
            "examples": "/langsmith/examples",
            "versions": f"/langsmith/datasets/{dataset.id}/versions",
        }
        path = paths[surface]
        params = {"dataset": str(dataset.id)} if surface == "examples" else {}
        for limit in [1, 100]:
            response = http.get(path, params={**params, "limit": limit})
            assert response.status_code == 200
            assert isinstance(response.json(), list)
            assert 1 <= len(response.json()) <= limit
        for limit in [0, 101]:
            response = http.get(path, params={**params, "limit": limit})
            assert response.status_code == 422
            assert isinstance(response.json()["detail"], str)
        for offset, status in [(1_000_000, 200), (1_000_001, 422)]:
            response = http.get(path, params={**params, "offset": offset})
            assert response.status_code == status
            if status == 200:
                assert response.json() == []
            else:
                assert isinstance(response.json()["detail"], str)
        assert client.read_example(example.id).inputs == {"q": "tiny"}
        assert client.read_dataset(dataset_id=dataset.id).example_count == 1
