"""Fingerprint drift is an explicit failure, never an observation conversion."""

import pytest
from orrery_oracle_live.probes import Probes, SchemaChanged


def test_migration_drift_refuses_run(tmp_path, monkeypatch):
    probes = Probes(tmp_path)
    monkeypatch.setattr(probes, "fingerprint", lambda: {"sha256": "changed"})
    with pytest.raises(SchemaChanged, match="update probes"):
        probes.validate_schema()
    probes.close()


def test_blob_path_cannot_escape_campaign_store(tmp_path):
    probes = Probes(tmp_path)
    with pytest.raises(ValueError, match="escapes"):
        probes.blob("orrery-blob:v1:1:" + "0" * 64 + ":../outside")
    probes.close()
