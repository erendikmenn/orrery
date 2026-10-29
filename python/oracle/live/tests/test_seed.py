"""The public seed option must control Hypothesis's actual sequence generator."""

from types import SimpleNamespace

from hypothesis import strategies as st
from hypothesis.stateful import RuleBasedStateMachine, rule
from orrery_oracle_live import machine


def test_seed_controls_generated_sequence(monkeypatch):
    recorded = []

    class RecordingMachine(RuleBasedStateMachine):
        def __init__(self, campaign):
            super().__init__()
            recorded.append([])

        @rule(value=st.integers(0, 1000000))
        def action(self, value):
            recorded[-1].append(value)

    monkeypatch.setattr(machine, "TracingMachine", RecordingMachine)

    def generate(seed):
        recorded.clear()
        machine.run(SimpleNamespace(seed=seed, strict=False), 8, 4)
        return [row[:] for row in recorded]

    first = generate(1234)
    assert generate(1234) == first
    assert generate(5678) != first
