"""Multipart lengths cannot truncate payloads; names cannot become blob paths."""

from __future__ import annotations

import datetime as dt
import json
import uuid
from pathlib import Path

import httpx
import pytest

from orrery_e2e.acceptance import server

pytestmark = pytest.mark.e2e


def _part(name: str, content_type: str, data: bytes) -> bytes:
    return (
        (
            f'--parts\r\nContent-Disposition: form-data; name="{name}"\r\n'
            f"Content-Type: {content_type}\r\nContent-Length: 0\r\n\r\n"
        ).encode()
        + data
        + b"\r\n"
    )


def test_acceptance_multipart_names_and_length_hints_cannot_change_blob_namespace(
    orrery_endpoint: str,
    tmp_path: Path,
) -> None:
    assert httpx.get(f"{orrery_endpoint}/healthz").text == "ok"
    run_id = str(uuid.uuid4())
    start = (dt.datetime.now(dt.UTC) - dt.timedelta(seconds=1)).isoformat()
    main = {"id": run_id, "name": "parts", "start_time": start, "inputs": {"base": True}}
    valid = ["normal", "/", "nested/name", "日本語", "x" * 1024]
    invalid = ["../escape", "x" * 1025]
    names = valid + invalid
    body = _part(f"post.{run_id}", "application/json; length=0", json.dumps(main).encode())
    body += _part(f"post.{run_id}.outputs", "application/json", b'{"complete":"all bytes"}')
    for index, name in enumerate(names):
        body += _part(
            f"attachment.{run_id}.{name}", "text/plain; length=0", f"data-{index}".encode()
        )
    body += b"--parts--\r\n"
    with server(tmp_path) as private, httpx.Client(base_url=private.endpoint, timeout=30) as http:
        response = http.post(
            "/langsmith/runs/multipart",
            content=body,
            headers={"content-type": "multipart/form-data; boundary=parts"},
        )
        assert response.status_code == 202
        assert response.json() == {}
        detail = http.get(f"/api/v1/runs/{run_id}")
        assert detail.status_code == 200
        assert detail.json()["inputs"]["value"] == main["inputs"]
        assert detail.json()["outputs"]["value"] == {"complete": "all bytes"}
        attached = {item["name"]: item for item in detail.json()["attachments"]}
        assert set(attached) == set(valid)
        legacy = http.get(f"/langsmith/runs/{run_id}")
        assert legacy.status_code == 200
        for index, name in enumerate(valid):
            assert attached[name]["content_type"] == "text/plain"
            assert attached[name]["size_bytes"] == len(f"data-{index}")
            signed = legacy.json()["s3_urls"][f"attachment.{name}"]
            assert signed["mime_type"] == "text/plain"
            downloaded = http.get(signed["presigned_url"])
            assert downloaded.status_code == 200
            assert downloaded.content == f"data-{index}".encode()
            assert downloaded.headers["content-disposition"] == "attachment"
            assert downloaded.headers["x-content-type-options"] == "nosniff"
            assert "sandbox" in downloaded.headers["content-security-policy"]
        files = sorted(path for path in private.blobs.glob("attachments/**/*") if path.is_file())
        assert len(files) == len(valid)
        # Main and output parts precede attachments; keys use actual part indices.
        assert {path.name for path in files} == {str(index + 2) for index in range(len(valid))}
        for path in files:
            assert path.resolve().is_relative_to(private.blobs.resolve())
            assert path.parent.parent.name == run_id
            assert uuid.UUID(path.parent.name).version == 5
        assert not (tmp_path / "escape").exists()
        assert len(private.archive()) == 1
        assert private.archive()[0][1] == body


def test_acceptance_nul_attachment_header_is_refused_without_a_run_or_archive(
    orrery_endpoint: str,
    tmp_path: Path,
) -> None:
    assert httpx.get(f"{orrery_endpoint}/healthz").text == "ok"
    run_id = str(uuid.uuid4())
    main = {
        "id": run_id,
        "name": "nul-header",
        "start_time": (dt.datetime.now(dt.UTC) - dt.timedelta(seconds=1)).isoformat(),
    }
    body = _part(f"post.{run_id}", "application/json", json.dumps(main).encode())
    body += _part(f"attachment.{run_id}.nul\0name", "text/plain", b"must-not-store")
    body += b"--parts--\r\n"
    with server(tmp_path) as private, httpx.Client(base_url=private.endpoint, timeout=30) as http:
        response = http.post(
            "/langsmith/runs/multipart",
            content=body,
            headers={"content-type": "multipart/form-data; boundary=parts"},
        )
        assert response.status_code == 422
        assert isinstance(response.json()["detail"], str)
        absent = http.get(f"/langsmith/runs/{run_id}")
        assert absent.status_code == 404
        assert isinstance(absent.json()["detail"], str)
        assert private.archive() == []
        assert not any(path.is_file() for path in private.blobs.glob("attachments/**/*"))
