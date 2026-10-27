-- trace_runs: the full merged state of every run in one trace, merged on read
-- from run_events with the same rule and merge key as runs (field-level
-- last-writer-wins, NULLs never overwrite; see 0002_runs.sql).
--
-- Serves trace loads and run detail: run_events is sorted by
-- (workspace_id, trace_id, ...), so this reads one contiguous range. Unlike
-- runs it returns full payloads (or previews plus blob pointers when
-- offloaded); select only the columns you need, since ClickHouse reads
-- columns independently. A payload's *_ref always comes from the same event
-- as the payload text, because both use the payload's presence as the
-- condition; the pointer is coalesced to '' inside the aggregate because
-- ClickHouse's argMax skips rows whose argument is NULL, which would
-- otherwise keep a stale pointer after a later inline value. Source columns
-- are qualified (e.*) because the output aliases reuse their names.
--
-- The derived fields (status, is_root, latency_ms) use the same expressions
-- as runs_merged, so a run reads the same in lists and in its trace.
--   SELECT ... FROM trace_runs(workspace_id = '...', trace_id = '...')
CREATE VIEW IF NOT EXISTS trace_runs AS
SELECT
    *,
    multiIf(isNotNull(error), 'error', isNotNull(end_time), 'success', 'pending') AS status,
    isNull(parent_run_id) AS is_root,
    if(
        isNotNull(end_time),
        greatest(toUnixTimestamp64Micro(assumeNotNull(end_time)) - toUnixTimestamp64Micro(start_time), 0) / 1000.,
        NULL
    ) AS latency_ms
FROM
(
    WITH (toUInt8(e.kind != 'heartbeat'), e.event_time, toUInt8(e.kind), e.seq, UUIDToNum(e.event_id)) AS merge_key
    SELECT
        e.workspace_id AS workspace_id,
        e.project_id AS project_id,
        e.trace_id AS trace_id,
        e.start_time AS start_time,
        e.run_id AS run_id,
        argMaxIf(e.name, merge_key, isNotNull(e.name)) AS name,
        argMaxIf(e.run_type, merge_key, isNotNull(e.run_type)) AS run_type,
        argMaxIf(e.parent_run_id, merge_key, isNotNull(e.parent_run_id)) AS parent_run_id,
        argMaxIf(e.dotted_order, merge_key, isNotNull(e.dotted_order)) AS dotted_order,
        argMaxIf(e.end_time, merge_key, isNotNull(e.end_time)) AS end_time,
        argMaxIf(e.first_token_time, merge_key, isNotNull(e.first_token_time)) AS first_token_time,
        argMaxIf(e.reference_example_id, merge_key, isNotNull(e.reference_example_id)) AS reference_example_id,
        argMaxIf(e.thread_id, merge_key, isNotNull(e.thread_id)) AS thread_id,
        argMaxIf(e.model, merge_key, isNotNull(e.model)) AS model,
        argMaxIf(e.provider, merge_key, isNotNull(e.provider)) AS provider,
        argMaxIf(e.tags, merge_key, e.tags_set = 1) AS tags,
        argMaxIf(e.metadata, merge_key, e.metadata_set = 1) AS metadata,
        argMaxIf(e.inputs, merge_key, isNotNull(e.inputs)) AS inputs,
        nullIf(argMaxIf(ifNull(e.inputs_ref, ''), merge_key, isNotNull(e.inputs)), '') AS inputs_ref,
        argMaxIf(e.outputs, merge_key, isNotNull(e.outputs)) AS outputs,
        nullIf(argMaxIf(ifNull(e.outputs_ref, ''), merge_key, isNotNull(e.outputs)), '') AS outputs_ref,
        argMaxIf(e.error, merge_key, isNotNull(e.error)) AS error,
        nullIf(argMaxIf(ifNull(e.error_ref, ''), merge_key, isNotNull(e.error)), '') AS error_ref,
        argMaxIf(e.events, merge_key, isNotNull(e.events)) AS events,
        nullIf(argMaxIf(ifNull(e.events_ref, ''), merge_key, isNotNull(e.events)), '') AS events_ref,
        argMaxIf(e.extra, merge_key, isNotNull(e.extra)) AS extra,
        nullIf(argMaxIf(ifNull(e.extra_ref, ''), merge_key, isNotNull(e.extra)), '') AS extra_ref,
        argMaxIf(e.serialized, merge_key, isNotNull(e.serialized)) AS serialized,
        nullIf(argMaxIf(ifNull(e.serialized_ref, ''), merge_key, isNotNull(e.serialized)), '') AS serialized_ref,
        argMaxIf(e.prompt_tokens, merge_key, isNotNull(e.prompt_tokens)) AS prompt_tokens,
        argMaxIf(e.completion_tokens, merge_key, isNotNull(e.completion_tokens)) AS completion_tokens,
        argMaxIf(e.total_tokens, merge_key, isNotNull(e.total_tokens)) AS total_tokens,
        argMaxIf(e.prompt_cost, merge_key, isNotNull(e.prompt_cost)) AS prompt_cost,
        argMaxIf(e.completion_cost, merge_key, isNotNull(e.completion_cost)) AS completion_cost,
        argMaxIf(e.total_cost, merge_key, isNotNull(e.total_cost)) AS total_cost,
        argMaxIf(e.usage_details, merge_key, isNotNull(e.usage_details)) AS usage_details,
        argMaxIf(e.attributes, merge_key, isNotNull(e.attributes)) AS attributes,
        argMaxIf(e.links, merge_key, isNotNull(e.links)) AS links,
        max(toUInt8(e.kind = 'start')) AS has_start,
        count() AS event_count,
        min(e.event_time) AS first_event_time,
        max(e.event_time) AS last_event_time,
        min(e.received_at) AS first_received_at,
        max(e.received_at) AS last_received_at,
        nullIf(max(if(e.kind = 'heartbeat', e.event_time, toDateTime64(0, 6, 'UTC'))), toDateTime64(0, 6, 'UTC')) AS last_heartbeat_at,
        nullIf(max(if(e.kind = 'heartbeat', e.received_at, toDateTime64(0, 6, 'UTC'))), toDateTime64(0, 6, 'UTC')) AS last_heartbeat_received_at
    FROM run_events AS e
    WHERE e.workspace_id = {workspace_id:UUID} AND e.trace_id = {trace_id:UUID}
    GROUP BY e.workspace_id, e.project_id, e.trace_id, e.start_time, e.run_id
);
