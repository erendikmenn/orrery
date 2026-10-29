"""Failure preservation and shrinking are tested independently of the service."""

from orrery_oracle_live.domains import runner
from orrery_oracle_live.domains.common import Context


def test_numeric_score_comparison_uses_json_arrays():
    context = Context("http://oracle.invalid", 1)
    try:
        context.check("score", [["id", 1]], [["id", 1.0]])
        assert context.checks[-1].status == "pass"
    finally:
        context.close()


def test_driver_exception_is_reported_without_exception_payload(monkeypatch):
    class BrokenMachine:
        def __init__(self, context):
            pass

        def setup(self):
            raise ValueError("must never be copied into reports")

    monkeypatch.setitem(runner.MACHINES, "broken", BrokenMachine)
    context, failure = runner.execute("http://oracle.invalid", "broken", 1, [])
    assert failure == "model/driver exception: ValueError"
    assert context.checks[0].status == "fail"
    assert "must never" not in str(context.checks)


def test_minimization_reexecutes_fresh_contexts(monkeypatch):
    class SequenceMachine:
        def __init__(self, context):
            self.c = context
            self.ready = False

        def setup(self):
            pass

        def step(self, action):
            if action["mode"] == "setup":
                self.ready = True
            elif action["mode"] == "fail" and self.ready:
                self.c.check("invariant", True, False)

    monkeypatch.setitem(runner.MACHINES, "sequence", SequenceMachine)
    plan = [{"mode": "noise"}, {"mode": "setup"}, {"mode": "noise"}, {"mode": "fail"}]
    minimal = runner.minimize("http://oracle.invalid", "sequence", 1, plan, "invariant")
    assert minimal == [{"mode": "setup"}, {"mode": "fail"}]


def test_queue_adopts_broker_lease_before_cancellation(monkeypatch):
    from orrery_oracle_live.domains import worker
    from orrery_oracle_live.domains.queue import QueueMachine

    context = Context("http://oracle.invalid", 1)
    machine = QueueMachine(context)
    machine.job = {"id": "job"}
    monkeypatch.setitem(worker._LEASES, "job", {"id": "job", "attempts": 1, "secret_role": "fake"})
    monkeypatch.setattr(
        context,
        "request",
        lambda *args, **kwargs: {"status": "cancelled", "attempts": 1, "max_attempts": 3},
    )
    try:
        machine.step({"mode": "cancel"})
        assert machine.model.status == "cancelled"
        assert machine.model.attempts == 1
        assert worker.pending("job") is None
    finally:
        context.close()


def test_known_timestamp_does_not_mask_a_score_failure():
    import pytest
    from orrery_oracle_live.domains.common import Divergence

    context = Context("http://oracle.invalid", 1)
    try:
        context.known_check("F-007", "created_at", "original", "recreated", 6)
        assert context.known == {"F-007"}
        assert context.checks[-1].status == "known_divergence"
        with pytest.raises(Divergence, match="score"):
            context.check("score", 1, 0)
        assert len(context.checks) == 2
    finally:
        context.close()


def test_known_finding_does_not_hide_first_unexpected_boundary():
    from orrery_oracle.report.trace_report import TraceReport, compare

    context = Context("http://oracle.invalid", 1)
    try:
        context.known_check("F-007", "created_at", "original", "recreated", 6)
        context.checks.append(compare(10, 1, 0, note="statistics"))
        report = TraceReport("feedback", "statistics", [], tuple(context.checks), "repro", "log")
        assert report.to_json()["first_failing_boundary"] == "state→aggregate"
        assert report.to_json()["verdict"] == "fail"
    finally:
        context.close()


def test_broker_transfers_credential_cleanup_to_the_sequence(monkeypatch):
    import os

    from orrery_oracle_live.domains import worker

    context = Context("http://oracle.invalid", 1)
    monkeypatch.setattr(worker, "provision", lambda: None)
    monkeypatch.setattr(context, "request", lambda *args: {"run_after": "1970-01-01T00:00:00Z"})
    monkeypatch.setenv("ORACLE_JOB_test", "not-a-real-key")
    monkeypatch.setitem(worker._LEASES, "job", {"id": "job", "secret_role": "ORACLE_JOB_test"})
    worker.lease(context, "job")
    context.close()
    assert "ORACLE_JOB_test" not in os.environ
    assert worker.pending("job") is None


def test_enqueue_observation_cannot_race_another_broker(monkeypatch):
    import threading

    from orrery_oracle_live.domains import worker
    from orrery_oracle_live.domains.queue import QueueMachine

    context = Context("http://oracle.invalid", 1)
    machine = QueueMachine(context)
    leased = threading.Event()
    threads = []

    def broker():
        with worker.synchronized():
            leased.set()

    def request(*args, **kwargs):
        thread = threading.Thread(target=broker)
        threads.append(thread)
        thread.start()
        return {
            "id": "job",
            "status": "leased" if leased.wait(0.02) else "queued",
            "max_attempts": 3,
        }

    monkeypatch.setattr(context, "setup", lambda *args, **kwargs: None)
    monkeypatch.setattr(context, "request", request)
    try:
        machine.setup()
        assert machine.model.status == "queued"
    finally:
        for thread in threads:
            thread.join(timeout=1)
        context.close()
    assert leased.is_set()


def test_backfill_running_after_six_seconds_is_not_a_divergence(monkeypatch):
    from types import SimpleNamespace
    from uuid import UUID

    from orrery_oracle_live.domains import rules

    context = Context("http://oracle.invalid", 1)
    machine = rules.RuleMachine(context)
    machine.rule = str(UUID(int=1))
    machine.evaluator = str(UUID(int=2))
    clock = [0.0]
    backfill = [0.0]
    monkeypatch.setattr(
        rules,
        "time",
        SimpleNamespace(
            monotonic=lambda: clock[0], sleep=lambda delay: clock.__setitem__(0, clock[0] + delay)
        ),
    )

    def request(method, path, *args, **kwargs):
        if path.startswith("/api/v1/jobs?"):
            return {"items": []}
        if method == "PUT":
            return {"revision": 2}
        if path.endswith("/backfill"):
            backfill[0] = clock[0]
            return {}
        return {"backfill": {"status": "done" if clock[0] - backfill[0] >= 7 else "running"}}

    monkeypatch.setattr(context, "request", request)
    try:
        machine.finalize()
        assert clock[0] - backfill[0] >= 7
        assert context.coverage["backfill-idempotency"] == 1
    finally:
        context.close()


def test_retry_clock_crossing_deadline_never_sleeps_negative(monkeypatch):
    from types import SimpleNamespace

    from orrery_oracle_live.domains import worker

    context = Context("http://oracle.invalid", 1)
    ticks = iter([0.5, 1.1, 1.2])
    delays = []
    monkeypatch.setattr(context, "request", lambda *args: {"run_after": "1970-01-01T00:00:01Z"})
    monkeypatch.setattr(
        worker, "time", SimpleNamespace(time=lambda: next(ticks), sleep=delays.append)
    )
    try:
        worker.wait_ready(context, "job")
        assert delays == [0]
    finally:
        context.close()


def test_exception_chain_retains_errno_without_messages():
    import errno
    import json

    import httpx

    try:
        try:
            raise OSError(errno.EMFILE, "must-not-appear")
        except OSError as cause:
            raise httpx.ConnectError("must-not-appear") from cause
    except httpx.ConnectError as exc:
        chain = runner.exception_chain(exc)
    assert {"type": "OSError", "errno": errno.EMFILE} in chain
    assert "must-not-appear" not in json.dumps(chain)


def test_failure_budget_drains_inflight_work_without_scheduling_the_whole_run(
    tmp_path, monkeypatch
):
    import json
    import sys
    from types import SimpleNamespace

    import pytest

    class Unavailable:
        spec = "data-model.md#2-tenancy-keys"

        def __init__(self, context):
            self.c = context

        @staticmethod
        def plan(context, steps):
            return []

        def setup(self):
            self.c.check("unavailable", True, False)

    monkeypatch.setitem(runner.MACHINES, "unavailable", Unavailable)
    monkeypatch.setattr(runner, "ROOT", tmp_path)
    binary = tmp_path / "target/debug/orrery"
    binary.parent.mkdir(parents=True)
    binary.write_bytes(b"unit fixture")
    monkeypatch.setattr(
        runner.subprocess,
        "run",
        lambda args, **kwargs: SimpleNamespace(
            stdout="fixture-commit" if args[1] == "rev-parse" else ""
        ),
    )
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "runner",
            "unavailable",
            "--sequences",
            "100",
            "--workers",
            "2",
            "--max-failures",
            "1",
            "--output",
            str(tmp_path / "output"),
        ],
    )
    with pytest.raises(SystemExit) as result:
        runner.main()
    assert result.value.code == 1
    summary = json.loads((tmp_path / "output/summary.json").read_text())
    assert summary["stopped_after_failure_limit"]
    assert summary["requested_sequences"] == 100
    assert 1 <= summary["counts"]["sequences"] <= 5
    assert summary["counts"]["failed"] == summary["counts"]["sequences"]
