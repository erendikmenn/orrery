-- runs: merged run state, one logical row per run, maintained by the
-- runs_mv materialized view from run_events.
--
-- Every mergeable field is an argMaxIf state ordered by the merge key and
-- conditioned on the field being provided, which implements field-level
-- last-writer-wins where NULLs never overwrite values. The merge key
-- (docs/contracts/data-model.md section 5.3) is
--   (precedence, event_time, phase, seq, event_id bytes):
-- precedence 0 for heartbeats and 1 otherwise (heartbeat snapshots are
-- provisional), phase = the kind's enum value (start < update < end at equal
-- event_time), and the event id in RFC 9562 byte order (UUIDToNum), because
-- ClickHouse's own UUID comparison does not follow byte order. Background
-- merges combine states in any order with the same result. Reads must finalize with argMaxIfMerge(...) GROUP BY the run key
-- (merge on read), which runs_merged does, so unmerged parts and open runs
-- are always correct and visible.
--
-- Payloads are kept here only as short previews for list queries; full
-- values are read from run_events (sorted by trace) on demand. Source
-- columns in runs_mv are qualified (e.*) because the output aliases reuse
-- their names.
CREATE TABLE IF NOT EXISTS runs
(
    workspace_id UUID,
    project_id UUID,
    start_time DateTime64(6, 'UTC'),
    run_id UUID,

    -- Part of the run identity, so every row of a run has the same value;
    -- runs_merged groups by it, so trace_id predicates reach idx_trace_id.
    trace_id SimpleAggregateFunction(any, UUID),

    name AggregateFunction(argMaxIf, Nullable(String), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    run_type AggregateFunction(argMaxIf, Nullable(String), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    parent_run_id AggregateFunction(argMaxIf, Nullable(UUID), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    dotted_order AggregateFunction(argMaxIf, Nullable(String), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    end_time AggregateFunction(argMaxIf, Nullable(DateTime64(6, 'UTC')), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    first_token_time AggregateFunction(argMaxIf, Nullable(DateTime64(6, 'UTC')), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    reference_example_id AggregateFunction(argMaxIf, Nullable(UUID), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    thread_id AggregateFunction(argMaxIf, Nullable(String), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    model AggregateFunction(argMaxIf, Nullable(String), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    provider AggregateFunction(argMaxIf, Nullable(String), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    tags AggregateFunction(argMaxIf, Array(String), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    metadata AggregateFunction(argMaxIf, Map(String, String), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    inputs_preview AggregateFunction(argMaxIf, Nullable(String), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    outputs_preview AggregateFunction(argMaxIf, Nullable(String), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    error_preview AggregateFunction(argMaxIf, Nullable(String), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    prompt_tokens AggregateFunction(argMaxIf, Nullable(UInt64), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    completion_tokens AggregateFunction(argMaxIf, Nullable(UInt64), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    total_tokens AggregateFunction(argMaxIf, Nullable(UInt64), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    prompt_cost AggregateFunction(argMaxIf, Nullable(Decimal(18, 9)), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    completion_cost AggregateFunction(argMaxIf, Nullable(Decimal(18, 9)), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),
    total_cost AggregateFunction(argMaxIf, Nullable(Decimal(18, 9)), Tuple(UInt8, DateTime64(6, 'UTC'), UInt8, UInt64, FixedString(16)), UInt8),

    -- Event bookkeeping: rule watermarks, live views, zombie detection.
    has_start SimpleAggregateFunction(max, UInt8),
    event_count SimpleAggregateFunction(sum, UInt64),
    first_event_time SimpleAggregateFunction(min, DateTime64(6, 'UTC')),
    last_event_time SimpleAggregateFunction(max, DateTime64(6, 'UTC')),
    first_received_at SimpleAggregateFunction(min, DateTime64(6, 'UTC')),
    last_received_at SimpleAggregateFunction(max, DateTime64(6, 'UTC')),
    -- The Unix epoch means "no heartbeat received". The producer's time of
    -- the latest heartbeat (for display) and the server's receive time of
    -- the latest heartbeat (for zombie detection, immune to producer clock
    -- skew).
    last_heartbeat_time SimpleAggregateFunction(max, DateTime64(6, 'UTC')),
    last_heartbeat_received_time SimpleAggregateFunction(max, DateTime64(6, 'UTC')),

    -- Lookups by id without the sort-key prefix (GET /runs/{id}, a trace's
    -- runs): prune granules instead of reading the whole workspace.
    INDEX idx_run_id run_id TYPE bloom_filter(0.001) GRANULARITY 1,
    INDEX idx_trace_id trace_id TYPE bloom_filter(0.001) GRANULARITY 1,
    -- "What changed since" scans (rule watermarks, live views, zombie
    -- sweeps) filter on last_received_at, which is not in the sort key. A
    -- run's rows are mostly received around its start_time, so per-granule
    -- min/max values are tight and old granules are skipped (runs_changed).
    INDEX idx_last_received last_received_at TYPE minmax GRANULARITY 1
)
ENGINE = AggregatingMergeTree
PARTITION BY toYYYYMM(start_time)
ORDER BY (workspace_id, project_id, start_time, run_id);

CREATE MATERIALIZED VIEW IF NOT EXISTS runs_mv TO runs AS
WITH (toUInt8(e.kind != 'heartbeat'), e.event_time, toUInt8(e.kind), e.seq, UUIDToNum(e.event_id)) AS merge_key
SELECT
    e.workspace_id AS workspace_id,
    e.project_id AS project_id,
    e.start_time AS start_time,
    e.run_id AS run_id,
    any(e.trace_id) AS trace_id,
    argMaxIfState(e.name, merge_key, isNotNull(e.name)) AS name,
    argMaxIfState(e.run_type, merge_key, isNotNull(e.run_type)) AS run_type,
    argMaxIfState(e.parent_run_id, merge_key, isNotNull(e.parent_run_id)) AS parent_run_id,
    argMaxIfState(e.dotted_order, merge_key, isNotNull(e.dotted_order)) AS dotted_order,
    argMaxIfState(e.end_time, merge_key, isNotNull(e.end_time)) AS end_time,
    argMaxIfState(e.first_token_time, merge_key, isNotNull(e.first_token_time)) AS first_token_time,
    argMaxIfState(e.reference_example_id, merge_key, isNotNull(e.reference_example_id)) AS reference_example_id,
    argMaxIfState(e.thread_id, merge_key, isNotNull(e.thread_id)) AS thread_id,
    argMaxIfState(e.model, merge_key, isNotNull(e.model)) AS model,
    argMaxIfState(e.provider, merge_key, isNotNull(e.provider)) AS provider,
    argMaxIfState(e.tags, merge_key, e.tags_set = 1) AS tags,
    argMaxIfState(e.metadata, merge_key, e.metadata_set = 1) AS metadata,
    argMaxIfState(substringUTF8(e.inputs, 1, 2048), merge_key, isNotNull(e.inputs)) AS inputs_preview,
    argMaxIfState(substringUTF8(e.outputs, 1, 2048), merge_key, isNotNull(e.outputs)) AS outputs_preview,
    argMaxIfState(substringUTF8(e.error, 1, 2048), merge_key, isNotNull(e.error)) AS error_preview,
    argMaxIfState(e.prompt_tokens, merge_key, isNotNull(e.prompt_tokens)) AS prompt_tokens,
    argMaxIfState(e.completion_tokens, merge_key, isNotNull(e.completion_tokens)) AS completion_tokens,
    argMaxIfState(e.total_tokens, merge_key, isNotNull(e.total_tokens)) AS total_tokens,
    argMaxIfState(e.prompt_cost, merge_key, isNotNull(e.prompt_cost)) AS prompt_cost,
    argMaxIfState(e.completion_cost, merge_key, isNotNull(e.completion_cost)) AS completion_cost,
    argMaxIfState(e.total_cost, merge_key, isNotNull(e.total_cost)) AS total_cost,
    max(toUInt8(e.kind = 'start')) AS has_start,
    toUInt64(count()) AS event_count,
    min(e.event_time) AS first_event_time,
    max(e.event_time) AS last_event_time,
    min(e.received_at) AS first_received_at,
    max(e.received_at) AS last_received_at,
    max(if(e.kind = 'heartbeat', e.event_time, toDateTime64(0, 6, 'UTC'))) AS last_heartbeat_time,
    max(if(e.kind = 'heartbeat', e.received_at, toDateTime64(0, 6, 'UTC'))) AS last_heartbeat_received_time
FROM run_events AS e
GROUP BY e.workspace_id, e.project_id, e.start_time, e.run_id;

-- runs_merged: the finalized merged state of every run in one workspace.
-- Parameterized, so a read cannot forget the workspace scope:
--   SELECT ... FROM runs_merged(workspace_id = '...') WHERE project_id = ...
-- Predicates on project_id, start_time and run_id are pushed down into the
-- primary key, and run_id and trace_id predicates into their bloom filters;
-- predicates on merged fields apply after the merge.
CREATE VIEW IF NOT EXISTS runs_merged AS
SELECT
    *,
    multiIf(isNotNull(error_preview), 'error', isNotNull(end_time), 'success', 'pending') AS status,
    isNull(parent_run_id) AS is_root,
    -- Clamped at 0: a JS end_time (whole milliseconds) can precede its
    -- start_time (milliseconds plus a counter as microseconds).
    if(
        isNotNull(end_time),
        greatest(toUnixTimestamp64Micro(assumeNotNull(end_time)) - toUnixTimestamp64Micro(start_time), 0) / 1000.,
        NULL
    ) AS latency_ms,
    nullIf(last_heartbeat_time, toDateTime64(0, 6, 'UTC')) AS last_heartbeat_at,
    nullIf(last_heartbeat_received_time, toDateTime64(0, 6, 'UTC')) AS last_heartbeat_received_at
FROM
(
    SELECT
        workspace_id,
        project_id,
        start_time,
        run_id,
        trace_id,
        argMaxIfMerge(name) AS name,
        argMaxIfMerge(run_type) AS run_type,
        argMaxIfMerge(parent_run_id) AS parent_run_id,
        argMaxIfMerge(dotted_order) AS dotted_order,
        argMaxIfMerge(end_time) AS end_time,
        argMaxIfMerge(first_token_time) AS first_token_time,
        argMaxIfMerge(reference_example_id) AS reference_example_id,
        argMaxIfMerge(thread_id) AS thread_id,
        argMaxIfMerge(model) AS model,
        argMaxIfMerge(provider) AS provider,
        argMaxIfMerge(tags) AS tags,
        argMaxIfMerge(metadata) AS metadata,
        argMaxIfMerge(inputs_preview) AS inputs_preview,
        argMaxIfMerge(outputs_preview) AS outputs_preview,
        argMaxIfMerge(error_preview) AS error_preview,
        argMaxIfMerge(prompt_tokens) AS prompt_tokens,
        argMaxIfMerge(completion_tokens) AS completion_tokens,
        argMaxIfMerge(total_tokens) AS total_tokens,
        argMaxIfMerge(prompt_cost) AS prompt_cost,
        argMaxIfMerge(completion_cost) AS completion_cost,
        argMaxIfMerge(total_cost) AS total_cost,
        max(has_start) AS has_start,
        sum(event_count) AS event_count,
        min(first_event_time) AS first_event_time,
        max(last_event_time) AS last_event_time,
        min(first_received_at) AS first_received_at,
        max(last_received_at) AS last_received_at,
        max(last_heartbeat_time) AS last_heartbeat_time,
        max(last_heartbeat_received_time) AS last_heartbeat_received_time
    FROM runs
    WHERE workspace_id = {workspace_id:UUID}
    GROUP BY workspace_id, project_id, start_time, run_id, trace_id
);

-- runs_changed: the merged state of the runs of one project that received an
-- event after `since` (rule watermarks, live views, zombie sweeps).
--   SELECT ... FROM runs_changed(workspace_id = '...', project_id = '...',
--                                since = '2026-10-27 10:00:00')
-- last_received_at is a merged value, so filtering runs_merged on it would
-- merge the project's whole history. Instead, the raw rows of runs are
-- pruned with idx_last_received to the keys of runs that changed (any row of
-- a changed run has a recent last_received_at, merged or not), and only
-- those runs are merged, through the primary key. A run that started long
-- ago and ended just now is found too, unlike with a start_time bound.
CREATE VIEW IF NOT EXISTS runs_changed AS
SELECT *
FROM runs_merged(workspace_id = {workspace_id:UUID})
WHERE project_id = {project_id:UUID}
    AND (start_time, run_id) IN (
        SELECT start_time, run_id
        FROM runs
        WHERE workspace_id = {workspace_id:UUID}
            AND project_id = {project_id:UUID}
            AND last_received_at > {since:DateTime64(6, 'UTC')}
    );
