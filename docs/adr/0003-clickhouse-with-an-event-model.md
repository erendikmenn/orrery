# 0003. ClickHouse with an event model for trace storage

- **Status:** Accepted
- **Date:** 2026-10-27

## Context

Agent traces are an unusual storage workload:

- **Runs arrive in pieces.** The LangSmith SDK creates a run with `POST` and
  finishes it with `PATCH`; for long-running agents the end can arrive minutes
  or hours after the start. Late updates (token usage, outputs, metadata) are
  normal. OpenTelemetry sends completed spans, and as of October 2026 has no
  standard for exporting in-progress spans.
- **Open spans must be visible.** orrery's later goal is tracing autonomous AI
  workers whose spans stay open for hours, with heartbeats and detection of
  crashed ("zombie") spans. A run that has started but not ended must show up
  in the UI.
- **Payloads dominate the bytes.** Inputs and outputs of 1 MB and more are
  common; full-text search over them is expected.
- **Queries are analytical and interactive:** filtered run tables, trace tree
  loads, threads, stats over time, experiment aggregates.

The research report found two camps. LangSmith (SmithDB) and Braintrust
(Brainstore) wrote custom Rust engines on object storage: an event-sourced LSM
with late materialization of payloads. That is the report's long-term
recommendation, but LangChain built SmithDB with about nine Rust engineers, and
Braintrust needed a second major component (Nitro) a year and a half later.
Langfuse, Opik, Laminar and Helicone run on ClickHouse. Langfuse v4 reached
speed on ClickHouse by moving to a wide, mostly immutable table where each
**completed** observation is written once, which by construction cannot show a
span until it ends.

ClickHouse (26.x) is the strongest off-the-shelf option: the JSON type is
production-ready since 25.3, lightweight updates arrived in 25.7, the text
index is GA since 26.2, and a managed offering exists. Its limits are known: no
B-tree point lookups (every lookup reads at least one 8,192-row granule),
background merges with no guaranteed timing, `FINAL` deduplication is costly,
read-after-write consistency needs expensive settings in replicated setups,
and search is token-based without BM25 or accelerated phrase search. The
report itself recommends starting on ClickHouse, with a raw event log kept
from day one, when a team has fewer than four storage engineers.

## Decision

Use **ClickHouse (26.x)** as the v1 trace store, accessed only through the
`Storage` trait in `orrery-storage`, with an **event model**:

- **A run is a sequence of events** (`start`, `update`, `end`, and the
  reserved `heartbeat`) appended to an append-only `run_events` table
  (`MergeTree`). A completed OTel span is a single `end` event with every
  field; a LangSmith `post`/`patch` pair is a `start` and an `update` or `end`.
- **Merge semantics:** the current value of each field is the value from the
  event with the greatest `(event_time, seq)` among events where the field is
  not null. Field-level last-writer-wins; nulls never overwrite values;
  `event_time` is the producer's event time where the protocol has one, and
  `seq` is a server-assigned, per-process monotonic sequence (the event id
  breaks remaining ties). The merge is commutative and idempotent.
- **Implementation:** a materialized view maintains a `runs` table
  (`AggregatingMergeTree`) holding `argMaxIf(field, (event_time, seq, event_id),
  field IS NOT NULL)` states per field. Queries finalize with
  `argMaxIfMerge(...) ... GROUP BY` the run key (merge on read), so unmerged
  parts and open runs are always correct and visible.
- **Feedback** is stored in a `ReplacingMergeTree` keyed by feedback id.
- **Search** uses the ClickHouse text index on the payload text columns of
  `run_events` (full values, or previews of offloaded values).
- **Payloads over 64 KiB are offloaded** to the blob store, and every raw
  ingested request is archived ([ADR 0006](0006-payload-offload-and-raw-event-archive.md)).
- **Engine-independence rules:** no ClickHouse SQL outside `orrery-storage`;
  every query is workspace-scoped and time-bounded; filters are passed as an
  AST, never as SQL strings; event semantics are defined in `orrery-core`, not
  in SQL.
- **Local mode** runs a real `clickhouse-server` container, never an embedded
  substitute with different semantics.
- The physical layout (sort keys, partitioning, projections, a possible
  "settled runs" table and rollups) is validated with a workload benchmark that
  injects late end events and 1 to 10 MB payloads before the schema is called
  stable.

### Replay and fallback strategy

The raw event archive ([ADR 0006](0006-payload-offload-and-raw-event-archive.md)) is the source of truth from which any trace
store can be rebuilt; ClickHouse holds a derived, rebuildable projection.

- **Schema changes:** create the new tables, replay the archive into them, swap.
  Replay is deterministic because request ids and `seq` blocks are recorded in
  the archive.
- **Moving to the custom Rust + S3 engine:** implement the `Storage` trait on the
  new engine and pass the same conformance suite; replay the archive into it;
  dual-write new events; compare results with shadow reads; cut over workspace
  by workspace. Payloads already live outside the engine and do not move.
- **If ClickHouse disappoints for a specific access pattern** (for example
  point lookups of huge traces), the same mechanism allows adding a specialized
  store for that pattern without touching ingest.

## Consequences

- Open and long-running runs are visible from day one, and the same model
  carries LangSmith's two-phase writes, OTel's complete spans and future
  heartbeats.
- orrery gets ClickHouse's aggregation speed, compression, text index and a
  managed cloud option without building a database.
- The custom engine remains a backend swap, not a rewrite, as long as the
  engine-independence rules hold.
- Reads pay for merge-on-read: filters on merged values (status, latency,
  tokens, metadata) run after the `GROUP BY`. This is acceptable at v1 volumes;
  a settled-runs table or rollups are the planned mitigation.
- Every event must resolve to the run's identity and start time so it lands in
  the right sort-key position; updates that omit them need a lookup.
- Point lookups are granule-bound, so trace loads need a sort order or
  projection by `(workspace_id, trace_id)`.
- Search is token-based: no stemming, no ranking, no accelerated substring
  search. A full-text match can come from an older, since-overwritten value.
- Local mode needs a ClickHouse container (roughly 0.6 to 1.1 GiB of memory at
  idle) next to Postgres.
- Merge and part tuning is an operational responsibility.
- Strategic risk: ClickHouse Inc. acquired Langfuse in January 2026, so
  ClickHouse's LLM-observability roadmap follows a competitor's needs. The
  `Storage` trait and the archive limit the exposure.

## Alternatives considered

- **Build the custom Rust + S3 engine now** (DataFusion + Parquet, later
  Vortex; SmithDB and Brainstore pattern). The report's best long-term option.
  Rejected for v1: it is a database-company-sized effort and would delay
  LangSmith parity by a long way. The `Storage` trait and the raw archive keep
  the path open.
- **Langfuse v4-style immutable, complete-only spans** (one wide table,
  `events_full` plus a truncated `events_core` view). Rejected: it cannot show a
  span before it ends, which contradicts the AI-worker goal, and LangSmith's
  two-phase writes would have to be buffered until the end event.
- **Whole-row upserts on `ReplacingMergeTree`** (Langfuse v3). Rejected: the
  writer must know the full previous row state, which ClickHouse cannot provide
  cheaply (read-after-write), and reads need `FINAL` or equivalent
  deduplication, which Langfuse called a hidden performance tax.
- **Lightweight `UPDATE` for every patch.** Rejected as the primary mechanism:
  each update is comparable to an `INSERT SELECT`, which does not scale to one
  update per run at ingest rates. It remains an option for rare edits.
- **Postgres for traces.** Rejected: both Langfuse (v2) and LangSmith (2023)
  outgrew it on write IOPS and analytics.
- **Apache Doris or StarRocks.** Rejected: Doris does not support flexible
  partial updates on tables with VARIANT columns, StarRocks' full-text index is
  still beta, and both have heavy frontend/backend process footprints for a
  local mode.
- **Elasticsearch or OpenSearch.** Rejected: every late update reindexes the
  whole document, storage is several times larger than ClickHouse in published
  comparisons, and it adds a second consistency and retention system.
- **Tempo- or Jaeger-style trace stores.** Rejected: built for infrastructure
  traces (Tempo truncates attributes over 2 KB by default and treats a trace as
  an indivisible unit), with no analytics for evaluation workloads.
