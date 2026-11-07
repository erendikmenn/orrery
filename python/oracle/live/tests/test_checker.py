"""The stop at the archive boundary, as the live step reaches it."""

import base64
import json
from types import SimpleNamespace
from uuid import UUID

import pytest
from orrery_oracle_live import checker as checker_module
from orrery_oracle_live.checker import Checker
from orrery_oracle_live.drivers import Answer, Request
from orrery_oracle_live.normalize import REVIEWED_RULES

from orrery_oracle.model.events import Envelope
from orrery_oracle.model.ids import uuid7

WORKSPACE = str(UUID(int=1))
METRIC = 'orrery_ingest_operations_total{{result="accepted"}} {count}\n'


class Reached(Exception):
    """The model was run: the step went past the boundary."""


class FakeDriver:
    scenario = "unreviewed mapping rules"

    def __init__(self, ledger):
        self.ledger = ledger
        self.client = SimpleNamespace(base_url="http://oracle.invalid/")
        self.accepted = 0

    def api(self, method, path):
        raw = base64.b64encode(METRIC.format(count=self.accepted).encode()).decode()
        return SimpleNamespace(status=200, body={"raw_b64": raw})

    def send(self, request, workspace):
        self.accepted += 1
        return Answer("req", 202, {}, {}, 1_000_000, 1_000_500)


def step(tmp_path, rules):
    """Runs one exchange whose archive record claims `rules`."""
    envelope = Envelope(uuid7(1_000, 1), 1_000_100, UUID(WORKSPACE), 20, 1, mapping_rules=rules)
    body = json.dumps({"id": str(UUID(int=2))}).encode()
    request = Request("POST", "/langsmith/runs", body, "langsmith-run", {})
    archived = SimpleNamespace(
        envelope=envelope, protocol=request.protocol, path=request.path, content_encoding=None
    )
    probes = SimpleNamespace(archive=lambda workspace, sent: archived)
    checker = Checker(FakeDriver(tmp_path / "ledger"), probes, tmp_path / "reports", "seed")
    return checker, checker.exchange(request, WORKSPACE)


@pytest.fixture(autouse=True)
def model_is_watched(monkeypatch):
    def reached(*args, **kwargs):
        raise Reached

    monkeypatch.setattr(checker_module, "normalize", reached)


def test_an_unreviewed_mapping_version_fails_l2_and_stops_the_step(tmp_path):
    rules = REVIEWED_RULES["langsmith"] + 1
    checker, failures = step(tmp_path, rules)
    assert failures == {"L2:C1/C2/O9 archive:/mapping_rules"}
    # L13 reads the metrics before the archive; L3 and on would need the model.
    assert {check.layer for check in checker.checks} == {0, 1, 2, 13}
    assert checker.failures.keys() == failures


def test_the_reviewed_mapping_version_passes_l2_and_reaches_the_model(tmp_path):
    with pytest.raises(Reached):
        step(tmp_path, REVIEWED_RULES["langsmith"])


@pytest.mark.parametrize(
    ("payload", "found"),
    [
        ('{"text":"plain"}', True),
        ('{"output":"{\\"text\\":\\"plain\\"}"}', True),
        ('{"text":"PLAIN_tail"}', True),
        ('{"text":"plainly"}', False),
        ('{"text":"éplain"}', False),
        # Section 4.3 folds U+0130 to I and U+0131 to i before lowering.
        ('{"text":"PLA\u0130N"}', True),
        ('{"text":"pla\u0131n"}', True),
        ('{"text":"PLA\u0130N_tail pla\u0131n"}', True),
    ],
)
def test_the_search_expectation_splits_tokens_as_section_4_3_does(payload, found):
    assert ("plain" in checker_module.search_tokens(payload)) is found


def test_the_search_fold_lowers_like_lower_utf8_after_the_turkish_replacements():
    # ClickHouse 26.8 lowerUTF8 gives "οδος σας" here, final sigma included.
    assert checker_module.search_fold("ΟΔΟΣ ΣΑΣ \u0130\u0131") == "οδος σας ii"
