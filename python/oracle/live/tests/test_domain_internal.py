"""Internal observations must detect corruption independently of HTTP reads."""

import json
from types import SimpleNamespace
from uuid import UUID

import pytest
from orrery_oracle_live.domains.common import Context, Divergence
from orrery_oracle_live.domains.internal import feedback_archive, metadata
from orrery_oracle_live.probes import Probes

from orrery_oracle.model.queue import JobModel


def test_sql_lease_key_presence_is_checked(tmp_path, monkeypatch):
    context = Context("http://oracle.invalid", 1)
    context.workspace = str(UUID(int=1))
    probes = Probes(tmp_path)
    model = JobModel()
    model.lease("worker")
    snapshot = {
        "jobs": [
            {
                "id": "job",
                "status": "leased",
                "attempts": 1,
                "max_attempts": 3,
                "key_present": False,
            }
        ]
    }
    monkeypatch.setattr(probes, "postgres", lambda *args: [{"snapshot": json.dumps(snapshot)}])
    machine = SimpleNamespace(name="queue", model=model, job={"id": "job"})
    try:
        with pytest.raises(Divergence, match="SQL job state"):
            metadata(context, probes, machine)
    finally:
        probes.close()
        context.close()


def test_accepted_feedback_requires_an_archive_record(tmp_path, monkeypatch):
    context = Context("http://oracle.invalid", 1)
    context.workspace = str(UUID(int=1))
    context.log.append(
        {
            "method": "POST",
            "path": "/langsmith/feedback",
            "role": None,
            "workspace": context.workspace,
            "status": 200,
            "body_base64": "e30=",
        }
    )
    probes = Probes(tmp_path)
    monkeypatch.setattr(probes, "archives", lambda workspace: [])
    try:
        with pytest.raises(Divergence, match="has archive record"):
            feedback_archive(context, probes)
    finally:
        probes.close()
        context.close()
