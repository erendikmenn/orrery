-- trace_runs: the full merged state of every run in one trace, merged on read
-- from run_events with the same rule as runs (field-level last-writer-wins by
-- (event_time, seq, event_id), NULLs never overwrite).
--
-- Serves trace loads and run detail: run_events is sorted by
-- (workspace_id, trace_id, ...), so this reads one contiguous range. Unlike
-- runs it returns full payloads (or previews plus blob pointers when
-- offloaded); select only the columns you need, since ClickHouse reads
-- columns independently. A payload's *_ref always comes from the same event
-- as the payload text, because both use the payload's presence as the
-- condition; the pointer is coalesced to '' inside the aggregate because
-- ClickHouse's argMax skips rows whose argument is NULL, which would
-- otherwise keep a stale pointer after a later inline value. Source columns are qualified (e.*) because the output aliases
-- reuse their names.
--   SELECT ... FROM trace_runs(workspace_id = '...', trace_id = '...')
CREATE VIEW IF NOT EXISTS trace_runs AS
SELECT
    e.workspace_id AS workspace_id,
    e.project_id AS project_id,
    e.trace_id AS trace_id,
    e.start_time AS start_time,
    e.run_id AS run_id,
    argMaxIf(e.name, (e.event_time, e.seq, e.event_id), isNotNull(e.name)) AS name,
    argMaxIf(e.run_type, (e.event_time, e.seq, e.event_id), isNotNull(e.run_type)) AS run_type,
    argMaxIf(e.parent_run_id, (e.event_time, e.seq, e.event_id), isNotNull(e.parent_run_id)) AS parent_run_id,
    argMaxIf(e.dotted_order, (e.event_time, e.seq, e.event_id), isNotNull(e.dotted_order)) AS dotted_order,
    argMaxIf(e.end_time, (e.event_time, e.seq, e.event_id), isNotNull(e.end_time)) AS end_time,
    argMaxIf(e.first_token_time, (e.event_time, e.seq, e.event_id), isNotNull(e.first_token_time)) AS first_token_time,
    argMaxIf(e.reference_example_id, (e.event_time, e.seq, e.event_id), isNotNull(e.reference_example_id)) AS reference_example_id,
    argMaxIf(e.thread_id, (e.event_time, e.seq, e.event_id), isNotNull(e.thread_id)) AS thread_id,
    argMaxIf(e.model, (e.event_time, e.seq, e.event_id), isNotNull(e.model)) AS model,
    argMaxIf(e.provider, (e.event_time, e.seq, e.event_id), isNotNull(e.provider)) AS provider,
    argMaxIf(e.tags, (e.event_time, e.seq, e.event_id), e.tags_set = 1) AS tags,
    argMaxIf(e.metadata, (e.event_time, e.seq, e.event_id), e.metadata_set = 1) AS metadata,
    argMaxIf(e.inputs, (e.event_time, e.seq, e.event_id), isNotNull(e.inputs)) AS inputs,
    nullIf(argMaxIf(ifNull(e.inputs_ref, ''), (e.event_time, e.seq, e.event_id), isNotNull(e.inputs)), '') AS inputs_ref,
    argMaxIf(e.outputs, (e.event_time, e.seq, e.event_id), isNotNull(e.outputs)) AS outputs,
    nullIf(argMaxIf(ifNull(e.outputs_ref, ''), (e.event_time, e.seq, e.event_id), isNotNull(e.outputs)), '') AS outputs_ref,
    argMaxIf(e.error, (e.event_time, e.seq, e.event_id), isNotNull(e.error)) AS error,
    nullIf(argMaxIf(ifNull(e.error_ref, ''), (e.event_time, e.seq, e.event_id), isNotNull(e.error)), '') AS error_ref,
    argMaxIf(e.events, (e.event_time, e.seq, e.event_id), isNotNull(e.events)) AS events,
    nullIf(argMaxIf(ifNull(e.events_ref, ''), (e.event_time, e.seq, e.event_id), isNotNull(e.events)), '') AS events_ref,
    argMaxIf(e.extra, (e.event_time, e.seq, e.event_id), isNotNull(e.extra)) AS extra,
    nullIf(argMaxIf(ifNull(e.extra_ref, ''), (e.event_time, e.seq, e.event_id), isNotNull(e.extra)), '') AS extra_ref,
    argMaxIf(e.serialized, (e.event_time, e.seq, e.event_id), isNotNull(e.serialized)) AS serialized,
    nullIf(argMaxIf(ifNull(e.serialized_ref, ''), (e.event_time, e.seq, e.event_id), isNotNull(e.serialized)), '') AS serialized_ref,
    argMaxIf(e.prompt_tokens, (e.event_time, e.seq, e.event_id), isNotNull(e.prompt_tokens)) AS prompt_tokens,
    argMaxIf(e.completion_tokens, (e.event_time, e.seq, e.event_id), isNotNull(e.completion_tokens)) AS completion_tokens,
    argMaxIf(e.total_tokens, (e.event_time, e.seq, e.event_id), isNotNull(e.total_tokens)) AS total_tokens,
    argMaxIf(e.prompt_cost, (e.event_time, e.seq, e.event_id), isNotNull(e.prompt_cost)) AS prompt_cost,
    argMaxIf(e.completion_cost, (e.event_time, e.seq, e.event_id), isNotNull(e.completion_cost)) AS completion_cost,
    argMaxIf(e.total_cost, (e.event_time, e.seq, e.event_id), isNotNull(e.total_cost)) AS total_cost,
    argMaxIf(e.usage_details, (e.event_time, e.seq, e.event_id), isNotNull(e.usage_details)) AS usage_details,
    argMaxIf(e.attributes, (e.event_time, e.seq, e.event_id), isNotNull(e.attributes)) AS attributes,
    argMaxIf(e.links, (e.event_time, e.seq, e.event_id), isNotNull(e.links)) AS links,
    max(toUInt8(e.kind = 'start')) AS has_start,
    count() AS event_count,
    max(e.event_time) AS last_event_time,
    max(e.received_at) AS last_received_at,
    nullIf(max(if(e.kind = 'heartbeat', e.event_time, toDateTime64(0, 6, 'UTC'))), toDateTime64(0, 6, 'UTC')) AS last_heartbeat_at
FROM run_events AS e
WHERE e.workspace_id = {workspace_id:UUID} AND e.trace_id = {trace_id:UUID}
GROUP BY e.workspace_id, e.project_id, e.trace_id, e.start_time, e.run_id;
