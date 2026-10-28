-- Exact flags of the merged run state that need no merge of payloads or
-- argMaxIf states: whether any event of a run provided an error, an end time
-- or a parent. Nulls never overwrite values (docs/contracts/data-model.md
-- section 5.3), so the merged error_preview, end_time and parent_run_id are
-- set exactly when one event provided them, and a run's flag is the max over
-- its rows. The derived status and is_root of runs_merged read them instead
-- of merging error_preview, end_time and parent_run_id for every run in a
-- range; stats, root-only lists, status filters and threads get cheaper
-- (docs/benchmarks.md, "Query API over HTTP").
--
-- No insert path changes and nothing is replayed: runs_mv does not name the
-- columns, so every inserted row computes them from its own partial states
-- with the DEFAULT expressions, and so do existing parts on read until
-- MATERIALIZE COLUMN (an asynchronous mutation) has written them.
ALTER TABLE runs ADD COLUMN IF NOT EXISTS has_error SimpleAggregateFunction(max, UInt8)
    DEFAULT isNotNull(finalizeAggregation(error_preview));
ALTER TABLE runs ADD COLUMN IF NOT EXISTS has_end SimpleAggregateFunction(max, UInt8)
    DEFAULT isNotNull(finalizeAggregation(end_time));
ALTER TABLE runs ADD COLUMN IF NOT EXISTS has_parent SimpleAggregateFunction(max, UInt8)
    DEFAULT isNotNull(finalizeAggregation(parent_run_id));
ALTER TABLE runs MATERIALIZE COLUMN has_error;
ALTER TABLE runs MATERIALIZE COLUMN has_end;
ALTER TABLE runs MATERIALIZE COLUMN has_parent;

-- runs_merged as in 0002_runs.sql, with status and is_root from the flags.
CREATE OR REPLACE VIEW runs_merged AS
SELECT
    *,
    multiIf(has_error = 1, 'error', has_end = 1, 'success', 'pending') AS status,
    has_parent = 0 AS is_root,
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
        max(last_heartbeat_received_time) AS last_heartbeat_received_time,
        max(has_error) AS has_error,
        max(has_end) AS has_end,
        max(has_parent) AS has_parent
    FROM runs
    WHERE workspace_id = {workspace_id:UUID}
    GROUP BY workspace_id, project_id, start_time, run_id, trace_id
);
