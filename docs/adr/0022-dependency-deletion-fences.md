# 0022. Fence work when its dependencies are deleted

- **Status:** Accepted; amended by [0035](0035-late-work-around-deleted-dependencies.md)
- **Date:** 2026-10-29

## Context

Campaign D24 requires sixteen resource-specific deletion outcomes. Soft deletion
does not invoke foreign-key delete actions. Asynchronous runner cleanup cannot
prevent admission between a tombstone and its next sweep. Trace, archive and
metadata stores do not share a transaction manager.

## Decision

Use Postgres transactional liveness checks and lifecycle triggers at admission
and tombstone boundaries, covering old and new binaries and both HTTP surfaces.
Row locks serialize admission with deletion. Acknowledged project deletion
disables rules, cancels queued rule work and cancels its experiment's work.
Unused leased rate-limit reservations are refunded on cancellation. Dataset
deletion disables its rules and terminalizes queued runner targets with
`dataset_deleted`; leased targets can finish from input already materialized by
the worker, but missing input is terminal. Refills stop at the fence.

Preserve immutable job provenance separately from nullable rule/experiment
associations. Project and dataset metadata are tombstones, not physical trace or
blob erasure. Deleted-project annotation items cannot be selected or submitted;
project and requested-dataset checks precede feedback/item-state writes. Keep
ADR 0018's queue/item lock ordering and reservation model. This decision does
not decide correction versus repeat submission; campaign D8 addresses that.

The normative sixteen outcomes are in data model section 12.1. Existing pinned
evaluator revisions and historical jobs do not retain provider credentials after
live references release them (D5). No worker creates missing dependencies as a
side effect. Transaction deadlocks/serialization failures return retryable 503;
Postgres rolls back the losing operation before a client can retry it.

## Consequences

Deletion can wait for admitted transactions; a deadlock can require retry. Jobs
and feedback retain history while their live associations and grants obey the
fence. No atomic cross-store commit or trace erasure is claimed. Provenance that
older code already discarded cannot be reconstructed. Deferred ingest retains
its existing deadline and name/default fallback, without resurrecting IDs.

## Alternatives considered

- **Asynchronous cancellation only.** Allows new jobs after acknowledged deletion.
- **Pin every dependency forever.** Prevents credential removal and makes
  ordinary resource deletion ineffective.
- **Cascade all data.** Erases audit history and cannot atomically cascade across
  Postgres, ClickHouse and object storage.
