# 0031. Traces without a root

- **Status:** Accepted; points 2 and 6 superseded by [0041](0041-runs-whose-parent-never-arrived.md) for `root_only` run listings and rules' default filter
- **Date:** 2026-11-07

## Context

A trace is rootless when none of its selected runs has `is_root`, over the whole
trace in the workspace. This is ordinary: an OTLP exporter sends a span when it
ends, so a trace is rootless from its first delivered child until its root is
delivered, and it stays rootless if the root is never delivered, because the
process died, the exporter lost the span, or the parent runs in a process that
does not export here.

Orrery had no per-trace view of such a trace: `root_only` lists and threads
leave a killed agent out, and every live OTel agent until it ends. The real-model
ledgers hold 83 rootless traces under tag `field` and 104 under `field-linux`. A
child standing in for the trace would read `success` in every one of them, and
four of those traces hold an error run that the child hides. One killed trace
has model runs of 17,494 and 17,591 tokens, 35,085 in total: giving a head its
trace's totals on a `run_type = llm` list would show 52,676.

The facts in dispute (outcome, whole-trace usage, delivery state) belong to a
trace, and orrery has no trace entity to hold them.

## Decision

1. A separate read carries them. `POST /api/v1/traces/query` returns one
   `TraceSummary` per trace ([data model 5.7](../contracts/data-model.md#57-traces-without-a-root)).
   LangSmith's query-traces API has the same shape.
2. `is_root`, `root_only`, `RunSummary`, every run read and the rollups do not
   change: a run reads the same whether or not its trace has a root. Nothing is
   stored or replayed, and no synthetic run is written.
3. Each trace has one head, which locates and names it. Unless it is a root, it
   is not the trace's input, output or outcome: those fields are null for a
   rootless trace, and `error_run_count` carries what is known.
4. `root_state` (`present`, `awaiting`, `absent`) is a delivery fact over server
   receive time, with the strict one-hour edge of the experiment rule. It is
   not a run status, and `absent` makes no claim about an agent.
5. `remote_parent` is a separate boolean, true only when every run whose parent
   is not stored carries both remote span flags.
6. A rule's default filter stays `is_root = true`: a head's payload is a child's,
   and a judge would score the wrong input and output. An explicit filter
   reaches any ended run, as before.
7. A thread's turn is a root run or the head of a rootless trace
   ([data model 7](../contracts/data-model.md#7-threads)). Outcome fields stay on
   root turns, and project stats count rootless traces beside `run_count`, in
   `/api/v1` only.

## Consequences

- `POST /traces/query` is a new heavy read, and project stats and threads pay for
  finding rootless traces. Whether a trace has a root is known only over all of
  it, so a page reads whole traces until no other can reach it, and a project
  with no rootless traces pays one more scan. Run queries do not change. The
  cost is [measured](../benchmarks.md#traces-without-a-root-2026-11-07).
- A root's arrival can change a trace's head, and with it its project, start
  time, stats bucket and position in a page. A turn can appear or vanish then,
  if a producer sets the thread id on only one side.
- A stored trace index is deferred. It needs its own decision if these reads
  outgrow their budget, and identity conflicts are unsolved for it. Without one,
  a losing identity can hide a rootless trace from a read that looks for
  rootless traces ([data model 14](../contracts/data-model.md#14-open-items)).
- `kill-in-model` stores nothing, so no read can show it. Only an orrery
  `SpanProcessor` exporting on span start
  ([architecture 16.1](../architecture.md#161-ai-workers-and-multi-agent-traces))
  fixes that, and an open root then reads `present`.
- `remote_parent` has no true positive on real data yet: no real external parent
  was captured. It rests on the OTLP definition of the flags.

## Alternatives considered

- **Document only.** A killed agent and every live OTel agent stay absent from
  per-trace views.
- **Redefine `is_root` as "parent not stored".** Several roots per trace, usage
  counted twice, and it breaks the meaning of the SDK's `is_root`.
- **Write a synthetic root.** ADR 0025 and data model 6 forbid it, and it invents
  an end and a status.
- **List the placeholder.** It has no name or payload, there can be several, and
  its `pending` is not an observation.
- **A head inside run reads, with head totals.** A killed agent counts as a
  success, tokens are counted twice, and one run has two token values. Renaming
  `root_only` to `heads_only` fails silently, since `RunQuery` and `StatsParams`
  refuse no unknown field, and it loses exact stats.
- **A run-level `scope` and `root_state`.** A list row still shows the child's
  `success`, and `RunSummary` is returned by every list and detail, so each would
  pay a whole-trace lookup. Its `rootless_*` counts are adopted.
- **An `external` root state, keyed on any top run being remote.** Four rootless
  ledger traces have a top span flagged remote, and all four are killed Codex
  agents, each with one remote span among 44 tops. It would tell a user a dead
  agent is healthy elsewhere. Requiring every top run to be remote gives no false
  positive over the 208 rootless ledger traces, and that rule is kept as
  `remote_parent`.
