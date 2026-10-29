# 0026. Separate time authority, eligibility and scheduling latency

- **Status:** Accepted
- **Date:** 2026-10-29

## Context

Campaign C1 identified that grace plus one two-second tick is not a latency
bound for a paginated, budgeted scheduler. Server activity, database leases
and elapsed deadlines also have different clock authorities. A single fake
wall clock would conceal those distinctions.

## Decision

Use ingest server receive timestamps for run activity and SDK experiment
heuristics. Scheduler wall time decides eligibility: a run's latest received
activity is eligible at `received_at <= now - grace`. Client event-time skew
does not affect that boundary. Ingest/scheduler server clock skew can delay
eligibility; deploy synchronized clocks. Cursors never move backward when wall
time moves backward. Grace is an eligibility boundary, not a start deadline.
The default two-second tick is a cadence after each completed pass, not a
per-run latency SLO under backlog. Bounded pages and least-recently-scanned
rule selection govern progress; monitor queue and cursor lag separately.

Use monotonic elapsed time for scheduler work budgets and request deadlines.
The budget is checked between rules, so a rule already in progress may finish
its bounded pages after it expires. Inject wall time and monotonic elapsed
time at the scheduler boundary for tests; the run-loop sleep remains a
configured production cadence. No public clock-advance endpoint is allowed.

Postgres remains authoritative for lease and reservation expiry/fencing.
Changing the scheduler's test clock must not advance database leases. Test
expiry races with isolated real Postgres transactions and explicit lease
boundaries, separately from scheduler tests.

The settle cursor only recovers rows visible before it passes their receive
time. A write delayed beyond both cursors, or a sufficiently skewed ingest
clock, can require an explicit rule backfill after the write becomes visible.
V1 does not promise automatic discovery after arbitrary write delay. Backfill
uses the durable idempotency receipts, so reconciliation does not re-execute
already accepted rule jobs.

Keep SDK experiment thresholds: an open root with activity less than one hour
old is running; otherwise SDK completion and the five-minute idle threshold
apply in their documented order. Equality reaches the threshold, and later
activity can reopen heuristic completion. This is compatibility presentation,
not proof of agent termination. Long-running worker liveness will require an
explicit heartbeat/snapshot protocol; runner-owned experiments use job state.

## Consequences

Exact boundary and skew tests need no sleep. Measured queue latency remains a
separate operational result, never inferred from the tick interval. The
bounded settle policy explicitly requires operator backfill for late visibility
outside its horizon.

## Alternatives considered

- One process-wide virtual clock conflates database and monotonic authority.
- A two-second latency guarantee would require admission/capacity bounds that
  the product has not established.
- Unbounded historical rescans would make each tick depend on retained history.
