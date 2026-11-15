# 0039. Attempts are consumed only by a job's own failures

- **Status:** Accepted
- **Date:** 2026-11-13

## Context

A job may consume `max_attempts` attempts (five for rule and experiment jobs).
Until now every lease consumed one: `attempts`, incremented at lease time, was
both the attempt counter and the number that fences a lease (the worker sends
it back with every heartbeat, completion and failure; job keys carry it).

The chaos lane's C-PG-03 killed Postgres while 128 evaluation leases were in
flight. Postgres was back within seconds, yet 91 to 217 of 300 jobs ended
`failed` in each of three runs, with no feedback on their runs. Their workers
had reported, over and over, `orrery answered 503 (unavailable) to writing
feedback` or `orrery is unreachable (ReadTimeout)`: every 503 was reported as
a retryable failure, consumed an attempt, came back after one to sixteen
seconds into the same overloaded API, and five such answers ended the job.
None of those failures was the job's: the evaluator ran and its result was
ready. Decision K3 of the robustness campaign settles which failures count.

## Decision

1. **An attempt is consumed only when the job ran and failed for its own
   reason:** an evaluator error, a provider's refusal or failure, the job's
   own deadline. Orrery-side unavailability does not consume one: a call to
   orrery answered 503 or 429, timed out or reached nothing (Postgres or
   ClickHouse down, the API restarting or overloaded), or a lease that
   expired because orrery could not answer its heartbeats.
2. **The lease epoch stays separate from the attempt counter.** `jobs.attempts`
   keeps its meaning, the leases a job has had: it grows with every lease and
   never decreases, so it still fences heartbeats, completions, failures and
   job keys, and an earlier lease's calls never match a later one. A new
   column, `requeues`, counts the leases that ended orrery-side; the attempts
   counted against `max_attempts` are `attempts - requeues`, which the API
   names `charged_attempts` (migration 0039). Manual retries add attempts to
   the charged count.
3. **How an orrery-side ending is known.** The worker says so: `POST
   /worker/jobs/{job_id}/fail` takes `cause: orrery_unavailable` (default
   `job`), and the eval worker sends it for 503, 429, a timeout or a transport
   error of its calls to orrery and to the LLM proxy (the proxy's provider
   errors, 502 and 504, remain the job's). The reaper knows it for an expiry
   when the lease was last taken or extended (`renewed_at`) before Postgres
   last started (`pg_postmaster_start_time()`): its heartbeats could not have
   been answered. Any other expiry is still charged, since the server cannot
   tell a worker that went away from an API it could not reach while
   Postgres stayed up.
4. **Requeues back off, capped.** An orrery-side ending requeues the job after
   1 s doubling per requeue up to 60 s, with equal jitter, and at least the
   `Retry-After` orrery answered (capped at 60 s), so a recovering orrery is
   not met by a synchronized retry storm.
5. **An age deadline bounds the requeues.** A job older than
   `QueueConfig::max_job_age` (a day by default) is failed instead of
   requeued, with a `last_error` that names the age deadline, so nothing loops
   forever on an orrery that never recovers, or on a worker that misreports.

## Consequences

- A store outage, an API restart or an overloaded API delays evaluations
  instead of failing them; the jobs succeed once orrery answers again, which
  is C-PG-03's target (every job succeeded, one feedback per run).
- `max_attempts` counts only real failures, so a job's error feedback on its
  last attempt (ADR 0016) is never produced by orrery's own trouble.
- A worker that claims `orrery_unavailable` for its own failures is retried
  until the age deadline; worker tokens are trusted with that, as they are
  with `retryable`.
- An expiry while the API is down but Postgres is up still consumes an
  attempt; the jobs' own failure reports, the common case C-PG-03 shows, are
  covered.
- During a rolling upgrade (ADR 0038), an N-1 process ignores `requeues` and
  counts every lease, as before; the column only grows the budget.
- `orrery_queue_job_outcomes_total` gains the outcome `requeued`.

## Alternatives considered

- **Refund the attempt counter.** Decrementing `attempts` would let a lease
  number repeat, so a stale lease of the same worker could pass the fence;
  the `first_leased_at` check of migration 0015 also ties `attempts` to
  leases.
- **A separate epoch column, `attempts` as the budget.** Changes what every
  N-1 process and worker reads in `attempts` mid-roll and what job keys
  carry; keeping `attempts` as the epoch and adding `requeues` is additive.
- **Never charge an expiry.** A job that crashes its worker every time would
  then run until the age deadline instead of its attempts.
- **Raise `max_attempts`.** Only moves the cliff: C-PG-03's API answered 503
  for over two minutes.
