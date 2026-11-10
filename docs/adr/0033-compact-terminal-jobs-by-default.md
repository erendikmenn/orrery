# 0033. Compact terminal jobs by default

- **Status:** Accepted; partially supersedes [0023](0023-terminal-job-retention.md)
- **Date:** 2026-11-07

## Context

[ADR 0023](0023-terminal-job-retention.md) built receipt-preserving compaction
but shipped it disabled as a rolling-upgrade gate. Nothing sets the switch, so a
default install never compacts and the `jobs` table and its indexes grow without
bound. Its loop had no leader and reported nothing a failing or held run could
not also report, and a long experiment's failures became unretryable within an
hour of the experiment ending. This ADR replaces ADR 0023's rollout paragraph and
its eligibility sentence. Everything else in ADR 0023 stands.

## Decision

**Eligibility.** A terminal job is eligible when `finished_at` is strictly
before the database-clock cutoff. If the job belongs to an experiment runner,
that runner must also not be running, and its own `finished_at` must be before
the cutoff. An experiment that outlives the retention period therefore keeps its
failures retryable for a full retention period after it ends.

**Default.** `ORRERY_JOB_COMPACTION_ENABLED` becomes true only after gates G1-G4
pass. The commit that flips it cites their recorded results. Until then it stays
false. After the flip, false is an operator hold. The hold is per process and
must be set on every `worker` and `all` process before boot, because the first
run starts at boot and deletion cannot be undone.

**Gates.**

- G1: tests prove rule and experiment counts, retained usage, and backfill after
  compaction.
- G2: on a table of 30M terminal jobs, lease plans are unchanged and lease p99
  is within 2x the 1M-row baseline.
- G3: the drain sustains at least 2x the sustained finish rate, measured under
  lease load, because a run may spend only 30 minutes of each hour.
- G4: `rule_stats` on one rule with 30M compacted receipts is p95 at most 1 s,
  with an index-only plan on the receipts branch.

G2-G4 are measured on the host that runs them, against a baseline rerun there,
and recorded in [docs/benchmarks.md](../benchmarks.md). If G3 fails, per-row
transactions are replaced by a set-based pass that keeps the runner-then-job
lock order. If G4 fails, a per-rule and per-experiment rollup is added before
the flip. A gate changes only with evidence recorded in a successor ADR.

**One runner, visible outcome.** One process at a time runs compaction, under a
session advisory lock. Every run logs its outcome, cutoff, rows compacted,
duration and remaining backlog. `queue_jobs_compacted_total`,
`queue_compaction_runs_total{outcome}` (`ok`, `partial`, `error`, `held`) and
`queue_compaction_last_success_timestamp_seconds` report it. The backlog is
sampled after failed and held runs as well. A process that does not run
compaction reports a backlog of 0, so operators take the maximum across
processes. Startup logs the retention period and whether compaction is enabled.
The lock is an optimization, not a fence: two processes may briefly both run,
and compaction stays correct through `FOR UPDATE SKIP LOCKED`.

**Receipt write.** Compaction upserts the receipt from the job row and deletes
the row only if exactly one receipt row was written, in the same transaction. A
job with a missing or wrongly identified receipt is repaired, never deleted
without one.

**Receipt lifetime.** Receipts last until physical workspace erasure. v1 has no
erasure path, so in v1 they are permanent. That includes `credential_check` and
`dry_run` receipts, whose random keys can never recur: they are kept so that
every compacted job has exactly one receipt, retry stays a uniform 409, and
usage stays recorded. A later ADR may expire a receipt only when its subject can
no longer return through replay, which means the raw archive has expired too or
a replay guard exists, and its counts are rolled up. Trace retention alone is
not enough.

**Rolling upgrades.** Every binary since migration 0021 resolves duplicates from
receipts, so N-1 stays correct against compacted data. No tag exists, so no
tagged upgrade can skip that binary. A binary older than 0021 must not run
against compacted data. It should fail with an error, not execute again, but
this is inferred and was not run.

**Scope.** The horizon bounds `jobs` detail only. It promises nothing about
traces, feedback, blobs, runner targets or the raw archive.

## Consequences

Job table size becomes bounded once the default flips. Receipts grow with every
admitted job, with no constant-space claim. On the first boot after the flip, an
install built before it loses detail past the horizon. Failed and cancelled jobs
can be retried only within the horizon. After that, a backfill skips their runs,
and only a new rule evaluates them. Job detail and `last_job_error` vanish at
the horizon; per-rule failure history past it would need its own rollup.

## Alternatives considered

- **Keep the switch off.** Leaves unbounded job tables in every default install.
- **Flip at once and prove it with a one-day soak.** Lands unproven deletion,
  and the soak cannot reach the row counts the 30-day default holds.
- **Delay the first run.** Restarts at every boot, so short sessions and restart
  loops never compact. No tagged install exists to protect.
- **Plain TTL delete without receipts.** An old backfill runs and charges again,
  and rule and experiment counts lose history.
- **Drop random-key receipts.** Small saving, and it breaks the uniform
  contract.
- **Expire receipts with trace retention.** Replay can bring the run back and
  charge again.
- **Partition by finish month.** Needs key changes, and retry moves rows.
  Reconsider only if the set-based drain also misses its gate.
