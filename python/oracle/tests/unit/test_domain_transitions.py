from dataclasses import asdict
from uuid import UUID

from orrery_oracle.model.annotation import AnnotationModel
from orrery_oracle.model.queue import JobModel, backoff_bounds
from orrery_oracle.model.rules import RuleRun, RuleTargetModel, expected_jobs, sampled
from orrery_oracle.model.tenancy import header_status, visible_ids


def test_fenced_calls_change_nothing_and_attempts_never_repeat():
    job = JobModel()
    job.lease("worker")
    before = asdict(job)
    for action in ("heartbeat", "complete", "fail"):
        assert job.transition(action, worker="old", attempt=1) == 409
        assert asdict(job) == before
    assert job.transition("fail", worker="worker", attempt=1) == 200
    assert job.status == "failed"
    assert job.transition("retry") == 200
    assert job.max_attempts == 4
    job.lease("worker")
    assert job.attempts == 2
    assert job.transition("complete", worker="worker", attempt=1) == 409
    assert job.transition("cancel") == 200
    assert job.transition("complete", worker="worker", attempt=2) == 409


def test_compaction_takes_only_terminal_jobs_past_both_horizons():
    for status in ("queued", "leased"):
        job = JobModel(status=status)
        assert not job.compact(before_cutoff=True)
        assert job.status == status
    for status in ("succeeded", "failed", "cancelled"):
        assert not JobModel(status=status).compact(before_cutoff=False)
        # A runner still running, or ended at or after the cutoff, holds it.
        assert not JobModel(status=status).compact(before_cutoff=True, runner_before_cutoff=False)
        job = JobModel(status=status)
        assert job.compact(before_cutoff=True, runner_before_cutoff=True)
        assert (job.status, job.outcome) == ("compacted", status)
    assert JobModel(status="failed").compact(before_cutoff=True)


def test_a_compacted_job_keeps_its_identity_and_refuses_every_transition():
    job = JobModel()
    job.lease("w")
    job.transition("fail", worker="w", attempt=1)
    assert job.detail() == 200
    assert job.compact(before_cutoff=True)
    before = asdict(job)
    assert job.detail() == 404
    assert job.transition("retry") == 409
    for action in ("cancel", "heartbeat", "complete", "fail"):
        assert job.transition(action, worker="w", attempt=1) == 404
    assert not job.enqueue_again()
    assert not job.compact(before_cutoff=True)
    assert asdict(job) == before
    with_detail = JobModel(status="failed")
    assert with_detail.transition("retry") == 200


def test_retry_exhaustion_and_jitter_bounds():
    job = JobModel(max_attempts=1)
    job.lease("w")
    job.transition("fail", worker="w", attempt=1, retryable=True)
    assert job.status == "failed"
    assert backoff_bounds(1) == (0.5, 1)
    assert backoff_bounds(2, 7) == (7, 7)
    assert backoff_bounds(20) == (450, 900)
    assert backoff_bounds(20, 4000) == (3600, 3600)


def test_sampling_vectors_and_eligibility():
    rule, evaluator = UUID(int=1), UUID(int=2)
    # Literal expected values; generated once with the documented SHA-256 encoding.
    assert sampled(rule, UUID(int=3), 1)
    assert not sampled(rule, UUID(int=3), 0)
    runs = [
        RuleRun(UUID(int=3)),
        RuleRun(UUID(int=4), ended=False),
        RuleRun(UUID(int=5), root=False),
        RuleRun(UUID(int=6), job_written=True),
    ]
    assert expected_jobs(rule, evaluator, runs, 1) == {
        f"rule:{rule}:run:{UUID(int=3)}:evaluator:{evaluator}"
    }
    assert len(expected_jobs(rule, evaluator, runs, 1, explicit_filter=True)) == 2
    assert expected_jobs(rule, evaluator, runs, 1, enabled=False) == set()


def test_reservation_renewal_expiry_and_counts():
    queue = AnnotationModel({"one": "pending", "two": "pending"})
    assert queue.reserve("a", 0, 10) == "one"
    assert queue.reserve("a", 1, 10) == "one"
    assert queue.reserve("b", 1, 10) == "two"
    assert queue.submit("one", "b", "completed", 2) == 409
    assert queue.submit("one", "b", "completed", 12) == 200
    assert queue.counts(12) == {"pending": 1, "completed": 1, "skipped": 0, "reserved": 0}


def test_an_annotation_item_accepts_one_submission():
    queue = AnnotationModel(states={"one": "pending"})
    assert queue.submit("one", "a", "skipped", 1) == 200
    assert queue.submit("one", "a", "completed", 2) == 409
    assert queue.submit("one", "b", "skipped", 3) == 409
    assert queue.states["one"] == "skipped"


def test_optional_headers_and_workspace_identity():
    owner, foreign = str(UUID(int=1)), str(UUID(int=2))
    assert header_status(owner, None, langsmith=False) == 200
    assert header_status(owner, foreign, langsmith=False) == 403
    assert header_status(owner, "bad", langsmith=False) == 400
    assert header_status(owner, "bad", langsmith=True) == 403
    assert visible_ids(
        owner, {(owner, "same"): "a", (foreign, "same"): "b", (foreign, "hidden"): "c"}
    ) == {"same"}


def test_a_deleted_target_ends_a_running_backfill_and_refuses_another():
    rule = RuleTargetModel()
    assert rule.start_backfill() == 202
    rule.delete_target()
    assert (rule.enabled, rule.backfill, rule.stop_reason) == (False, "done", "target_deleted")
    assert rule.start_backfill() == 404
    assert rule.enable() == 404
    assert rule.stop_reason == "target_deleted"
    rule.retarget()
    assert rule.stop_reason == "target_deleted"
    assert rule.enable() == 200
    assert rule.start_backfill() == 202
    assert (rule.backfill, rule.stop_reason) == ("running", None)


def test_a_whole_backfill_keeps_its_plain_ending_when_its_target_is_deleted():
    rule = RuleTargetModel()
    rule.start_backfill()
    rule.finish_backfill()
    rule.delete_target()
    assert (rule.backfill, rule.stop_reason) == ("done", None)


def test_a_deletion_ends_queued_work_and_lets_a_leased_job_finish_once():
    queued, target = JobModel(), JobModel()
    queued.fence("project_deleted")
    target.fence("dataset_deleted", target=True)
    assert (queued.status, target.status) == ("cancelled", "failed")
    assert queued.transition("retry") == 409
    assert target.transition("retry") == 409

    leased = JobModel()
    leased.lease("worker")
    leased.fence("project_deleted")
    assert leased.status == "leased"
    assert leased.transition("complete", worker="worker", attempt=1) == 200
    assert leased.status == "succeeded"


def test_a_failure_after_a_deletion_is_terminal_however_retryable():
    job = JobModel()
    job.lease("worker")
    job.fence("project_deleted")
    assert job.transition("expire", worker="worker", attempt=1, retryable=True) == 200
    assert job.status == "failed"
    assert job.transition("retry") == 409


def test_a_deleted_projects_items_leave_counts_next_and_submission():
    model = AnnotationModel(states={"gone": "pending", "done": "completed", "kept": "pending"})
    assert model.reserve("alice", 0, 10) == "gone"
    assert model.counts(1) == {"pending": 2, "completed": 1, "skipped": 0, "reserved": 1}
    model.delete_project({"gone", "done"})
    assert model.counts(1) == {"pending": 1, "completed": 0, "skipped": 0, "reserved": 0}
    assert model.reserve("alice", 1, 10) == "kept"
    assert model.submit("gone", "alice", "completed", 1) == 404
    assert model.states["gone"] == "pending"


def test_a_default_rule_skips_a_rootless_head_and_an_explicit_filter_reaches_it():
    rule, evaluator, head = UUID(int=1), UUID(int=2), UUID(int=3)
    runs = [RuleRun(head, root=False)]
    assert expected_jobs(rule, evaluator, runs, 1) == set()
    assert expected_jobs(rule, evaluator, runs, 1, explicit_filter=True) == {
        f"rule:{rule}:run:{head}:evaluator:{evaluator}"
    }
