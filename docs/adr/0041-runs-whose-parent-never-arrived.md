# 0041. Runs whose parent never arrived

- **Status:** Accepted; supersedes points 2 and 6 of [0031](0031-traces-without-a-root.md) for `root_only` run listings and rules' default filter
- **Date:** 2026-11-14

## Context

An OpenTelemetry SDK exports a span when it ends. When an agent is killed, its
root span never leaves the process, while the children that finished did
(RL-015 of the real-LLM campaign, `docs/testing/real-llm.md`). By the data
model a run is a root when it has no parent id, so these surviving runs are
nobody's root: the `root_only` runs table lists none of them
(`L9.search.roots` is 0 in `field-linux` and `live-linux`, 31 report rows of
the killed scenarios) and a rule with the default filter `is_root = true`
never evaluates them, although they are stored and a query for all runs finds
them. [ADR 0031](0031-traces-without-a-root.md) gave such traces a
`TraceSummary`, a head and `root_state`, and made the head a thread turn, but
left `root_only` and the rule default unchanged.

The trace view already shows these runs under a provisional placeholder whose
time is its earliest child's (F-006, decision L1, data model 6). A live trace
looks the same while its root is still running, so a listing cannot treat a
missing parent as final at once.

## Decision

1. A run is listed as a root, marked `parent_missing: true`, when its parent is
   not stored, its trace has no root (over the whole trace, every project and
   start time, with the selected identities of data model 5.5), and the trace
   has **settled**: no run of it was received for the settle window. The window
   is the rule scheduler's settle horizon (`SETTLE_HORIZON`, 2 minutes), the
   time after which every accepted event is visible to reads.
   `ORRERY_PARENT_SETTLE_SECONDS` sets the listings' window for a deployment;
   rules use the scheduler's horizon.
   Missing-parent membership keeps the full selected identity
   `(project_id, start_time, trace_id, run_id)` through the read, so a losing
   identity never inherits its marker or rule eligibility.
   The full key also survives page selection and late materialization, including
   usage-sorted or usage-filtered pages spanning several projects.
2. It is a read fact. Nothing is stored or replayed, no event or run is
   written, `is_root` stays false, and the archive is untouched. When the
   parent arrives, the trace has a root, the run is a child, and the next read
   shows the parent: ordinary last-writer-wins, nothing to undo.
3. `root_only` run queries of `/api/v1` list such runs beside the roots, every
   run of the trace whose parent is not stored (a run under one of them is not
   listed). The usage they show is their own subtree's rollup, never the
   trace's totals, so no token is counted twice.
   Usage filters, sorting and page cursors make the same per-row choice:
   a listed row with `is_root` uses trace totals, and a missing-parent row
   uses its selected run's subtree rollup, even when another identity with
   a different start time has a different parent.
4. A rule with the default filter reaches them: the scan pass that stays the
   settle horizon behind (the settle pass, or the fresh pass when the grace is
   at least the horizon) adds, for each window its cursor moves over, the ended
   runs of the rule's projects in rootless traces whose last event falls in the
   window, sampled and keyed like any run. A trace is seen when its last event
   is passed, which is when it settled. Explicit filters already reach any ended
   run. A job enqueued before the parent arrived stays.
   Each bounded page reads the ordinary and missing-parent streams with the
   same exclusive lower and inclusive upper receive bounds. Missing-parent
   positions use the latest selected receive time of the whole trace, then the
   child's start time and run id in byte order; the child's summary retains its
   own receive time. Candidate discovery includes every trace changed in the
   receive window: a sparse end/update can omit its parent's field while its
   earlier start is outside the window. Whole selected identities determine
   parent membership and rootlessness, never the partial row's `has_parent`.
   Eligibility is applied before limiting either stream.
   Only their common completed prefix moves the existing cursor. If their
   combined prefix exceeds the queue's 10,000-job transaction limit, it stops
   at that limit's last concrete position. A concrete position at the upper
   receive bound still has a tail to scan; the end-of-window position follows
   every concrete position at that time. Each pass keeps its page budget and
   atomically commits jobs with the cursor, including sampled-out pages.
   Equal positions for conflicting identities need one eligible representative:
   the rule's existing job key names the logical run id, not every identity.
5. Threads keep ADR 0031's turn: the head of a rootless trace. A trace has one
   turn whatever the number of runs listed for their missing parent.
6. The UI marks such a row "parent missing" in the runs table, and the trace
   view notes "Parent missing" on a run rendered under a placeholder.
7. Unchanged: the `is_root` filter field, project statistics (rootless traces
   stay in `rootless_trace_count`, never in `run_count`), experiment root runs
   and every LangSmith-compatible read.

## Consequences

- A killed agent's surviving runs reach the runs table, its threads and its
  rules two minutes after its last span.
- A live agent whose root is open and that exports nothing for the window
  shows its top runs as `parent_missing` roots until it sends again or its root
  arrives. The marker says only that no parent was received, as `absent` does.
- A trace can list several runs in a root-only page, one per run whose parent
  is missing. Counting traces is `POST /traces/query`'s job.
- A `root_only` read scans the range's parented raw rows for candidate traces,
  then reads each candidate's whole trace under the selected-identity rule.
  A local root can lose to an identity outside the range, so it cannot exclude
  the trace early. Rooted traces containing children may pay this whole-trace
  check too; the existing heavy-read queue and deadline bound the work.
- A rule's settle pass reads the rootless traces received in its window once per
  page: a bounded, workspace-wide scan by receive time.
- This preserves future continuation; it does not rewind a cursor already
  advanced by an older, incomplete scan. Such omissions require explicit
  backfill or an operator-controlled rewind.
- A judge given such a run scores a child's input and output. That is what the
  rule's user sees in the runs table too; ADR 0031 kept it away from the default
  filter for that reason, and RL-015 showed that reaching nothing is worse.

## Alternatives considered

- **Keep ADR 0031 as it is.** The killed agent stays out of the runs table and
  rules (RL-015).
- **Store a synthetic root.** Forbidden by data model 6 and ADR 0025: it invents
  an end and a status, and replay would have to reproduce it.
- **Redefine `is_root` as "parent not stored".** Every live OTel trace would have
  roots that flip as spans arrive, the `is_root` filter of LangSmith clients
  would change, and stats would count usage twice.
- **List only the trace's head.** One row per trace, but a killed Codex agent has
  dozens of top runs, and a rule would evaluate one of them: the others stay
  unreachable.
- **A settle window of an hour (ADR 0031's `absent`).** Rules and listings would
  lag a killed agent by an hour; the scheduler's settle horizon is already the
  time after which a read is final.
