# 0023. Compact terminal jobs while retaining idempotency receipts

- **Status:** Accepted; partially superseded by [0033](0033-compact-terminal-jobs-by-default.md):
  its eligibility sentence and its rollout paragraph
- **Date:** 2026-10-29

## Context

Campaign D23 requires bounded terminal-job detail without allowing an old replay
or backfill to execute and charge again. Job results can contain customer data;
retaining every payload indefinitely is unnecessary. Running experiments still
need their jobs for progress and retry decisions.

## Decision

Retain terminal detail for 30 days by default, configurable with
`ORRERY_JOB_RETENTION_DAYS` (1–36500). An hourly worker/all loop compacts eligible
rows in passes of at most 500 until the backlog is cleared or 30 minutes are
spent, and exports what remains as `queue_compaction_backlog`. Eligibility is strictly `finished_at < cutoff`;
the database clock determines the cutoff. Active jobs and jobs associated with
a running experiment are ineligible. No job detail is a pin for another job:
revision, example and trace grants reference their own stores. Future job-detail
pins must participate in this exclusion before they are introduced.

A durable workspace-scoped receipt claims each idempotency key transactionally
before admission and retains the original job ID until physical workspace
erasure. Compaction copies outcome, kind, priority, usage, timestamps and immutable
rule/experiment provenance, then deletes detail in the same transaction. Payload,
result, error text and grants are not in the receipt. Receipts remain included
in aggregate job counts. A detail lookup after compaction is 404; retry is 409.
Re-enqueue returns the original identity with `created: false`, never execution.
An experiment retry that would need compacted failures is also 409.

Compaction locks experiment state before job rows, matching runner operations.
Enqueue and compaction share the durable receipt, so a concurrent duplicate sees
the same identity regardless of which commits first. Workspace erasure cascades
receipts; soft project/rule deletion retains immutable provenance.

Deploy the receipt-aware binaries to every enqueueing process before enabling
the compactor. `ORRERY_JOB_COMPACTION_ENABLED` defaults to false for this rollout;
set it to true after the fleet upgrade. An older binary can run against the
additive schema before compaction, but must not be rolled back into a fleet that
has compacted detail. Back up/restore receipts together with metadata.

## Consequences

Full job rows and their large fields have a bounded retention horizon. Small
receipts still grow with unique business work; no constant-space claim is made.
Operators can extend retention before a cutoff passes but cannot restore already
compacted payloads. Durable trace/feedback/archive retention remains separate.

## Alternatives considered

- **Delete without receipts.** Makes replay execute and charge again.
- **Retain full rows forever.** Retains unnecessary customer payloads and indexes.
- **Expire deduplication keys too.** Changes the lifetime idempotency contract.
