# 0016. Evaluator revisions, rules and the rule scheduler

- **Status:** Accepted
- **Date:** 2026-10-29

## Context

Milestone 2b adds evaluators (LLM-as-judge and Python code), the rules
that attach them to runs, the scheduler that turns new runs into
`evaluate_run` jobs, and the Python worker's execution of those jobs
([architecture sections 5.4 and 10](../architecture.md#10-evaluators)).
Several questions were open or underspecified:

1. A job runs seconds to hours after it was enqueued (backfills, retries).
   If it reads the evaluator's *current* definition, an edit changes the
   meaning of jobs already queued, and a job's grants (the credential and
   model its key may call) can disagree with the definition it executes.
   If every job carries the definition, the queue stores the same prompt
   or source thousands of times.
2. The prompt template syntax, the shape of the judge's output schema and
   how it maps to feedback, and what a code evaluator returns.
3. What the rule watermark guarantees. `last_received_at` is assigned when
   a request arrives, but the request's rows become visible to reads only
   when it has been processed: normally within a second, at worst after
   the write deadline (30 s) or, for a LangSmith update that waited for
   its run's create, after the deferral window (60 s). A watermark that
   passes a receive time before its rows are visible misses them for good.
4. How several `worker` (and `all`) processes share the scheduling
   without missing or duplicating jobs, and how backfills over months of
   runs stay bounded.
5. What happens when an evaluator fails: a judge that answers invalid
   JSON, a code evaluator that raises.

## Decision

**Evaluator revisions.** Every create and replace of an evaluator writes
an immutable revision (`evaluator_revisions`, numbered from 1); the
evaluator row holds the current one. A job names the revision it
evaluates with (`{evaluator_id, revision}` in its payload and grants), the
worker reads exactly that revision with its job key
(`GET /api/v1/evaluators/{id}/revisions/{revision}`), and the feedback it
writes records it. Queued jobs keep the meaning they had when they were
enqueued, grants and definition never disagree, and a job row stays small.
An evaluator's definition is stored as JSON text, not `jsonb`, so the
order of the judge's output properties survives (the model answers them
in that order: reasoning before the score is a common pattern).

**Templates.** Message contents are templates with `{{ path }}`
variables (mustache's variable tag only: no sections, partials or
escaping). A path is a root, `inputs`, `outputs`, `reference_outputs` or
`metadata` (the run's), then `.`-separated keys (a digits-only key also
indexes an array). A string value is inserted as it is, any other value as
compact JSON. Unknown roots and malformed tags are refused when the
evaluator is written; a path without a value for a run is an evaluator
error for that run. LangSmith's evaluator prompts use the same names
(`inputs`, `outputs`, `reference_outputs`).

**Judge output.** The output schema is a JSON Schema object of 1 to 20
properties, each `boolean`, `number`, `integer` or `string` (optionally
with an `enum`, or `minimum` and `maximum`), every property required.
Each property is a feedback key: a boolean or number becomes the score,
a string the value. An optional `comment_field` names a string property
whose text becomes the comment of every entry instead of a key. The
worker asks for `response_format` `json_schema` (strict) unless the
evaluator says `json_object`; when the provider refuses `json_schema`
(422 from the proxy) it asks once more in JSON mode with the schema in
the system message. The answer is validated against the schema; an
answer that does not parse or validate is an evaluator error (no repair
loop).

**Code evaluators** define `evaluate(run, example)`, called with plain
dicts, and return `{"key", "score", "value", "comment"}` or
`{"results": [...]}` of those, with keys among the evaluator's declared
`feedback_keys` (1 to 20, required for code). They run in a separate
`python -I` process with an empty environment, a fresh temporary working
directory, CPU, address-space, file-size and file limits, a wall-clock
limit, JSON on stdin and stdout, and an output cap. This prevents
accidents, not attacks ([architecture section 10](../architecture.md#10-evaluators)).

**Evaluator errors** (a missing template value, an invalid answer, a
code evaluator that raised, timed out or returned an invalid result, a
provider that refused the request) are written as error feedback
(`extra.error: true`, the message as comment) on every feedback key of
the evaluator, so feedback statistics count them, and the job ends
`failed` without a retry, so the jobs API and the rule's statistics show
them. Transient failures (provider 429 and 5xx, timeouts, orrery being
unavailable) are retried; on the job's last attempt they are written as
error feedback too. A dry run reports evaluator errors in its result
instead. On success, the worker removes its deterministic feedback entries
for declared keys absent from the new result before completing the job.
The removal is retryable and idempotent; it never deletes another job's
feedback. Thus a manual retry returning fewer keys cannot leave stale
error feedback in aggregates. If feedback validation rejects any returned
result, the worker replaces partial successes with deterministic error
entries for every declared key before failing the job. The attempt trace
and logical root outcome are emitted after this validation, so they report
the rejection too. Feedback and trace writes are separate operations; consumers
that need the final trace and reconciled feedback wait for the job's terminal
outcome, not merely the first visible feedback entry. If the server also refuses
error entries or is unreachable,
that write failure remains visible rather than claiming reconciliation succeeded.

Dry-run feedback previews retain every key and score but shorten comments
and value text to a 48 KiB aggregate serialized budget, including JSON
escaping. This leaves space for completion metadata under the 64 KiB job
result limit. A permanent completion rejection is reported as a terminal
job failure with the response status/code, rather than left to lease expiry.

**Retry traces.** The deterministic evaluator root represents orchestration,
with its latest `outputs.outcome` (`success` or `error`) and results/error
replaced together on each attempt. Each attempt is a separate child run;
its `error` records failure permanently. The root never writes an `error`
field: null-ignoring run merges cannot clear it on automatic or manual
retry. Its trace status describes completion of orchestration; the job
status and `outputs.outcome` describe the evaluator's result. Historical
roots written before this correction retain their original error under
the append-only merge contract; this change does not rewrite that history.

**Rules and cursors.** A rule evaluates runs that ended (status `success`
or `error`), match its filter (`is_root = true` when it has none) and
were not written by a job (`extra.metadata.orrery_job_id`), sampled by
`hash(rule_id, run_id) < sampling_rate` (the first 8 bytes of a SHA-256,
so every scan samples alike). Its scan follows two cursors over
`(last_received_at, start_time, run_id)` through the changed-runs read:

- the **fresh** cursor follows `now - grace` (the rule's grace period,
  10 s by default), so a run is evaluated shortly after it went quiet and
  updates that arrive within the grace period are seen;
- the **settle** cursor follows `now - max(grace, 120 s)` and rescans
  the same runs once more, which catches the runs whose rows became
  visible after the fresh cursor had passed their receive time.

The idempotency key `rule:{rule_id}:run:{run_id}:evaluator:{evaluator_id}`
makes the second scan enqueue only what the first one missed. Each pass
reads pages of at most 500 runs and stores its cursor after each page,
so a tick's work is bounded and a restart resumes where the last page
ended. Project and experiment rules scan their project, dataset rules
the dataset's 1,000 most recently created experiments; an experiment
rule starts at the beginning of its experiment, the others at their
creation (a backfill covers the past). Re-enabling a disabled rule moves
its cursors to the present.

**One scheduler, safe without it.** The scheduler runs in the `worker`
and `all` roles. One process at a time leads: it holds a session-level
Postgres advisory lock on a dedicated connection and checks that
connection before every tick; the others try to take the lock every few
seconds, so a leader that dies is replaced within seconds. Correctness
does not depend on the lock: a page's jobs are enqueued in the same
transaction that advances its cursor, with the rule row locked and the
cursor compared with the one the page was read from, so two schedulers
that read the same page enqueue its jobs once and one of them discards
its work.

**Backfills** evaluate runs by start time over a past range at backfill
priority, with the same idempotency keys (a run evaluated online is not
evaluated again). They walk the rule's projects in id order, a page of
200 runs at a time, store their position after every page (so they
resume after a restart), and add a page only while the rule has fewer
than 2,000 queued backfill jobs, so a backfill of a year of runs never
floods the queue.

**Decision evaluators** (architecture section 16.2) plug in as another
evaluator kind: a definition of typed questions and a `DecisionProvider`
in the worker, with the same revisions, rules, jobs and feedback (the
distribution in `value` and `extra`). The kind enumeration, the job
payload's `evaluator` reference and the worker's dispatch by kind are open
for it; nothing else changes.

## Consequences

- Feedback names the exact evaluator revision that produced it, and
  editing an evaluator never changes jobs already queued.
- Every run is read about twice by its rules' scans; the reads are pruned
  by receive time, so their cost follows the number of new runs.
- Online evaluation starts `grace` seconds after a run's last event plus
  up to one tick; runs whose rows became visible late are evaluated up to
  two minutes later.
- A dataset with more than 1,000 experiments is only followed in its
  1,000 newest; older ones need a backfill.
- A worker that dies mid-job leaves its lease to expire; the reaper queues
  the job again, and its deterministic feedback ids make the retry
  overwrite, never duplicate, what an attempt wrote.

## Alternatives considered

- **Jobs that read the evaluator's current definition.** Rejected: queued
  jobs would change meaning on every edit, and the job's grants (credential
  and model) could disagree with what it executes.
- **The definition inline in every job.** Rejected: the same prompt or
  source stored once per job. Dry runs, which are rare and test unsaved
  definitions, do carry it inline.
- **One cursor that waits for every write to become visible** (`now - 2
  min`). Rejected: every online evaluation would wait two minutes.
- **A low watermark of the receive times still in flight**, published by
  every ingest process. Rejected for v1: coordination between every
  ingest process for a guarantee the settle pass gives with a second read.
- **A leader lease in a table with heartbeats.** Not needed: the advisory
  lock ends with the leader's session, and correctness rests on the
  per-page compare-and-set, not on the lock.
- **Jinja or f-string templates.** Rejected: Jinja is a language (loops,
  filters, attribute access) that would run in the worker on every job;
  f-strings collide with JSON in prompts. The mustache variable tag is
  what LangSmith's prompt UI uses.
