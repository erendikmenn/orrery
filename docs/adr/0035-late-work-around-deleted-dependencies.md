# 0035. Late work around deleted dependencies

- **Status:** Accepted
- **Date:** 2026-11-07
- **Amends:** [ADR 0022](0022-dependency-deletion-fences.md), [ADR 0010](0010-checked-in-contracts.md)

## Context

Real SDK patches name their project by name, so the fence must decide where late
updates go. A running experiment's judges were outside the credential fence.

Every patch the real-model ledgers recorded carried `session_name` with a null
`session_id`, so the case the contract had specified carefully (a patch naming
no project) was not the production path. Live traffic also recreates a deleted
name within milliseconds, so a run in flight at a deletion usually meets a live
project of that name, not a missing one. Replay handed its deferred updates to
the live queue, which expires by the wall clock, so an old update reached
`default` at the next tick.

## Decision

1. A run's first event fixes its project across a deletion: late patches of a run
   under a same-named tombstone follow the identity. This is the only named-patch
   identity lookup, gated by start time before the latest same-named deletion,
   and narrows ADR 0010's no-lookup rule.
2. Replay refuses updates of runs whose create it refused, and resolves deferrals
   by receive time, never wall clock.
3. Running experiments retain the credentials of their pinned evaluator
   revisions. This narrows ADR 0022's D5 sentence; historical jobs and finished
   experiments still retain nothing.
4. Leased jobs file feedback non-strictly on granted runs.

A tombstone is a fence on new business work, not erasure. [Data model
12.1](../contracts/data-model.md#121-deletion-fences-and-retained-history) is the
single source of the outcomes, now eighteen rows, and
[LC 4.7](../contracts/langsmith-compat.md#47-project-resolution) states the name
rule. Rule backfills end `done` with a `stop_reason`, mirroring an experiment's
`finished` plus `stop_reason`, because a closed status enum should not widen for
generated clients. The deletion fences stamp both reasons, in the deletion's
transaction, for every binary and every ending.

## Consequences

Runs may be completed under tombstones. A rebuild omits them; their feedback
remains. Replays of archives holding such patches now differ from what live wrote:
fragments in `default` or a recreated project disappear, so under the data model
8.4 replay rule those replays go to fresh tables. No archive format or
`mapping_rules` change is needed, because this is placement, not field mapping.

Within the 60 s cache window of a missed notification, another process may still
split a run. Postgres stays the authority on tombstones until the archive carries
them, so a Postgres restore older than a deletion brings the project back. A
rename in flight splits a run the same way and is not covered here. A replay keeps
its refused runs in memory, about 50 bytes a run, and its deferred updates until
the archive passes the hour their window ends in. Records of one receive hour are
ordered by node, so an update can replay before its create across nodes, and with
a random node id one restart is enough. An update of a run the replay does not
know yet therefore waits, named or not, and the create decides at its release: a
refused run loses it, and otherwise a named one goes to the project it named. Only
a create received after the hour the update's window ends in comes too late.

The crash and race matrix runs under `just test-integration`
(`crates/orrery-meta/tests/deletion_fences.rs`,
`crates/orrery-api/tests/deletion_outcomes.rs`,
`crates/orrery-server/tests/deletion_kill_points.rs`), where the last kills the
real binary. The robustness harness keeps its own port and project ranges, and
this matrix does not need its split topology. Rows 1, 3, 4, 5, 6, 9, 11, 17 and 18
also run with the same names in two workspaces. The other rows do not: their fences
key on ids or workspace-scoped names, and
`crates/orrery-api/tests/tenant_isolation.rs` shows their routes hide foreign ids.
That is narrower than tenant isolation for every row, and
`tests/registry/families/f-del.toml` records it.

## Alternatives considered

- **Paperwork only.** Leaves the rule scan loop, the `item_counts` drift and a
  silent `stop_reason`.
- **Document the split.** By-id reads would lose end, outputs and usage for
  in-flight runs at every deletion under load, and a start-less fragment would
  fill a recreated project.
- **Drop late named patches.** The run would stay pending forever, inconsistent
  with the project-less path, for no gain.
- **Every patch follows identity.** A storage lookup per patch breaks ADR 0010's
  no-lookup rule.
- **A tombstone ends rule-job feedback.** Contradicts the principle that a leased
  job finishes while its output target survives, and discards a paid evaluation
  although a human may still write feedback on the same run.
- **Revoke leased rule jobs like runner-owned ones.** Reverses ADR 0022 for no user
  gain and adds locking to the fence.
- **Narrow the credential fence to the target credential.** Every remaining
  evaluation would fail with no warning at delete time.
- **Refuse or cascade the delete.** Contradicts ADR 0022 and the unconditional SDK
  `DELETE` contract.
