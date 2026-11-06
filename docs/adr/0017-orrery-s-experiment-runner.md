# 0017. orrery's experiment runner

- **Status:** Accepted
- **Date:** 2026-10-29

## Context

Experiments so far come from the LangSmith SDK's `evaluate()`: the
client runs the target per example and sends the runs. orrery's own
runner (`POST /api/v1/experiments`, [architecture 5.5](../architecture.md#55-offline-experiment))
runs the target itself, through the job queue and the eval worker, so
an experiment can be started from the UI or the API without client
code. The target kind of v1 is decided (an OpenAI-compatible chat
completion through the LLM proxy, [ADR 0013](0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md));
how the runner works was not:

1. **Which examples, and how many jobs at once.** A dataset may hold
   100,000 examples and an experiment may repeat each up to 10 times.
   Enqueueing every item at creation puts a million rows in the queue at
   once, and a user wants to cap how hard one experiment hits a provider
   (`max_concurrency`) independently of the credential's rate limits.
2. **The target run's identity across attempts.** A job may be leased
   several times (expired leases, provider 429s). Run state is
   last-writer-wins per field, but an error is sticky: an event that sets
   `error` makes the run an error for good ([data model 5.4](../contracts/data-model.md#54-consequences)).
   A target run written with an error by a failed attempt cannot be
   repaired by a later, successful one.
3. **Who enqueues the evaluator jobs**, without giving the worker an
   enqueue right, and what happens when that enqueue and the completion
   disagree (one committed, the other not).
4. **Status, cancel and retry.** The SDK's experiments derive their status
   from run activity ([data model 11](../contracts/data-model.md#11-datasets-examples-and-experiments)),
   because the SDK never says it is done. orrery knows exactly which jobs
   an experiment still has.
5. **Rules.** Runs written by a job carry `extra.metadata.orrery_job_id`
   and rules skip them, so a rule on `evaluators` cannot feed itself; but
   dataset rules must apply to the runner's experiments like to the SDK's.

## Decision

**The experiment.** `POST /api/v1/experiments` names a dataset and a
version (a number, a tag or an `as_of` time; the latest by default),
optional splits, the target, up to 10 evaluators (their current
revisions are pinned), repetitions (1 to 10) and `max_concurrency` (1 to
100, default 10). One transaction creates the experiment project (kind
`experiment`, the resolved `reference_dataset_version`), its runner row
(`experiment_runners`: the configuration, the planned run count, the
enumeration cursor, the state) and the first window of target jobs. The
response is the experiment (202). The resolved version must exist (at
least 1); a never-written dataset or an `as_of` before its first version
is 400. A real version with no examples matching the selected splits
creates an immediately finished, zero-item experiment.

**Items and the window.** An item is an (example, repetition) pair of
the pinned version, enumerated in the dataset's list order (newest first
by creation time and id) with a cursor stored on the runner row. At most
`max_concurrency` of the experiment's `run_experiment_target` jobs are
queued or leased at a time; refills take the next items from the cursor.
A refill locks the runner row, counts the active target jobs from a
partial index of the experiment's own jobs, enqueues the next items
(idempotency key `experiment:{id}:example:{example}:rep:{n}`, priority
`experiment`) and moves the cursor, all in one transaction, so concurrent
refills never exceed the window or skip an item. Refills run when the
experiment is created, when a target job completes or fails, and on the
orchestration tick of the `worker` (and `all`) role every 2 s, which also
picks up slots freed by the reaper, cancels and retries. Every process
may tick: runner rows are taken with `FOR UPDATE SKIP LOCKED`; no leader
is needed. Every path that touches an experiment's jobs and its runner
row locks the runner row first, so they never deadlock.

**The target run.** A target job's root run has a deterministic id
(`RunId::for_job` of its idempotency key, also its trace id), lives in
the experiment project, starts at the job's first lease (so every attempt
writes the same identity) and carries `reference_example_id`; its LLM
call is an `llm` child with the provider's usage, so the root's tokens
and cost roll up. The worker writes the tree once, when the attempt's
outcome is known:

- the call answered: the root with `outputs` `{"output": <content>}`;
  the job completes with `{"run_id"}`;
- a **target error**, which another attempt would repeat (a template
  variable the example does not have, a provider that refused the request:
  a 422 from the proxy naming the provider's status): the root and the
  call with the error; the job completes with `{"run_id", "error"}`. Missing template variables
  are detected before any provider call; they are non-retryable target results. The
  item has a result, an errored run, as in the SDK's `evaluate()`, and
  its evaluators run on it;
- a **transient failure** (a provider 429 or 5xx, a timeout, orrery
  unavailable) or a worker failure: nothing is written and the job fails
  (retryable or not). A job that runs out of attempts has no run, so a
  retry later writes a clean one.

The job key's trace grant names the experiment, the trace and the
reference example: ingest refuses a run of the job that names another
reference example. Target runs carry `extra.metadata.orrery_target_job_id`,
not `orrery_job_id`, so rules evaluate them.

**Evaluator jobs.** orrery enqueues them, not the worker: the completion
of a target job (`POST /worker/jobs/{id}/complete`) checks that its
result names the job's run, and in the same transaction enqueues one
`evaluate_run` job per pinned evaluator revision for that run
(idempotency key `experiment:{id}:run:{run}:evaluator:{evaluator}`,
priority `experiment`, the experiment's id on the job) and refills the
window. A completion that does not commit enqueues nothing; a retried
completion enqueues nothing twice.

**State, status and progress.** The runner row's state is `running`,
`finished` or `cancelled`. An experiment finishes when the cursor is
exhausted and none of its own jobs (targets and its evaluators' jobs, not
those of rules) is queued or leased: checked by every refill. Its API
`status` is `running` while running and `finished` otherwise; its end
time is when it finished or was cancelled. `progress` counts the planned
runs, the items not enqueued yet, and the target and evaluator jobs per
status, from a partial index on `(experiment_id, kind, status)`.

**Cancel and retry.** `POST /experiments/{id}/cancel` marks it
`cancelled` and cancels its queued and leased jobs (a cancelled lease's
key stops working at once); nothing more is enqueued. `POST
/experiments/{id}/retry` (not on a cancelled experiment) queues its
failed evaluator jobs again at once, records the time of the request, and
makes it `running`: refills then queue its target jobs that failed before
that time again, within the window, before they take new items. Both
are 409 for an experiment of the SDK.

**Rules and evaluator origins.** The runner's experiments are experiments
like the SDK's: dataset rules scan them and their target runs. A directly
attached evaluator and a dataset rule using the same evaluator are
independent requests (campaign decision D8): both run and both write feedback,
with distinct deterministic feedback IDs and their own
idempotency keys and origin metadata. Direct attachments pin a revision;
rules retain their own revision, filter, sampling and timing policy.
Silently deduplicating them would discard one of those policies. Only
direct evaluations count toward the runner's progress and completion. Feedback
source metadata records `trigger` (`rule`, `runner` or `manual`), `job_id`,
the pinned evaluator ID/revision, and applicable `rule_id`/`experiment_id`.

Runner ownership is explicit on jobs (`runner_owned`), not inferred from
`rule_id IS NULL`: deleting a rule clears that foreign key on historical
jobs and must not transfer their ownership. The progress index selects
owned jobs. A generic `/jobs/{id}/retry` refuses runner-owned jobs (409);
the experiment retry endpoint owns their concurrency window.

**Transaction lock order.** Completion locks the runner, then the fenced
job, then the union of its old rate-limit buckets and the target and
pinned evaluators' current buckets in global key order. Enqueue and
refund reuse these locks. Bulk cancellation and reaping lock their jobs
before locking the union of their buckets. This avoids inverted bucket
locks when two experiments use the same credentials in different roles.

## Consequences

- The queue holds at most `max_concurrency` target jobs per running
  experiment, whatever the dataset's size; the runner row is a hot row
  per experiment (its completions serialize on it), which bounds one
  experiment's completion rate.
- A target error is a result, not a failure: retrying failed items never
  meets a sticky error, and a run that errored for a deterministic reason
  is not retried in vain. A provider refusal that was in fact transient is
  recorded as an error; retrying it needs a new experiment.
- In-flight target runs are not visible while their call runs (the tree
  is written at the end of the attempt); the job's `leased` status is.
  A retried item's latency includes its earlier attempts, since the root
  starts at the first lease (the `llm` child has the call's own times).
- Completion and refill read the pinned evaluators' revisions and
  credentials before the transaction, so a credential deleted meanwhile
  fails those evaluator jobs, as it fails a rule's.

## Alternatives considered

- **Enqueue every item at creation.** Simplest, but unbounded queue rows
  per experiment and no concurrency cap other than rate limits.
- **A concurrency limit in the lease** (a per-experiment slot counter
  the lease checks and every lifecycle path maintains). Exact without an
  orchestrator, but every path that ends a lease (completion, failure,
  cancel, the reaper, manual retries) must keep the counter right, and
  the hot counter row sits in the lease transaction of every worker.
- **A run per attempt** (the attempt in the run id). Leaves an open or
  errored run of every failed attempt in the experiment, counted by its
  aggregates and shown in comparisons.
- **The worker enqueues evaluator jobs.** Needs an enqueue grant on job
  keys and leaves a window where the target job completed and its
  evaluations were never enqueued.
- **Status derived from run activity, as for the SDK's experiments.**
  orrery knows its own jobs; the activity heuristics would report
  `finished` during a long provider backoff.
