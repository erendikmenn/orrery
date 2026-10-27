-- run_events: the append-only event log. One row per run event.
--
-- A run is a sequence of events (start, update, end, heartbeat). Every event
-- carries the run identity (workspace_id, project_id, trace_id, run_id,
-- start_time); every other field is NULL (or *_set = 0 for Array/Map fields)
-- when the event does not provide it. The current state of a run is the
-- field-level last-writer-wins merge of its events ordered by the merge key
-- (precedence, event_time, phase, seq, event_id bytes), all derived from
-- these columns; see docs/contracts/data-model.md section 5.3.
--
-- The sort key starts with (workspace_id, trace_id) so a whole trace, with
-- every field of every event, is one contiguous range: trace loads and run
-- detail reads merge on read from this table.
CREATE TABLE IF NOT EXISTS run_events
(
    -- Run identity: identical on every event of a run.
    workspace_id UUID,
    project_id UUID,
    trace_id UUID,
    run_id UUID,
    start_time DateTime64(6, 'UTC'),

    -- Event envelope.
    event_id UUID,
    seq UInt64,
    kind Enum8('start' = 1, 'update' = 2, 'end' = 3, 'heartbeat' = 4),
    event_time DateTime64(6, 'UTC'),
    received_at DateTime64(6, 'UTC'),
    source Enum8('langsmith' = 1, 'otlp' = 2, 'orrery' = 3),
    request_id UUID,

    -- Scalar run fields. NULL means "not provided by this event".
    name Nullable(String),
    run_type LowCardinality(Nullable(String)),
    parent_run_id Nullable(UUID),
    dotted_order Nullable(String),
    end_time Nullable(DateTime64(6, 'UTC')),
    first_token_time Nullable(DateTime64(6, 'UTC')),
    reference_example_id Nullable(UUID),
    thread_id Nullable(String),
    model LowCardinality(Nullable(String)),
    provider LowCardinality(Nullable(String)),

    -- Array/Map fields cannot be Nullable; *_set = 1 means "provided".
    tags Array(LowCardinality(String)),
    tags_set UInt8,
    -- Flattened top-level extra.metadata, used for filtering only. String
    -- values are stored raw, other JSON values as JSON text.
    metadata Map(LowCardinality(String), String),
    metadata_set UInt8,

    -- Payload fields: the full JSON text when stored inline, a truncated
    -- preview when offloaded to the blob store (then *_ref is the pointer).
    inputs Nullable(String),
    inputs_ref Nullable(String),
    outputs Nullable(String),
    outputs_ref Nullable(String),
    error Nullable(String),
    error_ref Nullable(String),
    events Nullable(String),
    events_ref Nullable(String),
    extra Nullable(String),
    extra_ref Nullable(String),
    serialized Nullable(String),
    serialized_ref Nullable(String),

    -- Usage and cost (cost in USD).
    prompt_tokens Nullable(UInt64),
    completion_tokens Nullable(UInt64),
    total_tokens Nullable(UInt64),
    prompt_cost Nullable(Decimal(18, 9)),
    completion_cost Nullable(Decimal(18, 9)),
    total_cost Nullable(Decimal(18, 9)),
    usage_details Nullable(String),

    -- OpenTelemetry: raw attributes (span, resource, scope) and span links,
    -- as JSON text.
    attributes Nullable(String),
    links Nullable(String),

    INDEX idx_run_id run_id TYPE bloom_filter(0.001) GRANULARITY 1,
    INDEX idx_thread_id thread_id TYPE bloom_filter(0.01) GRANULARITY 1,
    INDEX idx_metadata_keys mapKeys(metadata) TYPE bloom_filter(0.01) GRANULARITY 1,
    INDEX idx_metadata_values mapValues(metadata) TYPE bloom_filter(0.01) GRANULARITY 1,
    -- Full-text search (ClickHouse text index, GA since 26.2), on the search
    -- fold of each payload column (docs/contracts/data-model.md section 4.3):
    --   lowerUTF8(replaceAll(replaceAll(ifNull(col, ''), 'İ', 'I'), 'ı', 'i'))
    -- Queries apply the same expression to the column and to the needle
    -- string, so matching is case-insensitive for non-ASCII text and does not
    -- depend on whether the planner uses the index:
    --   hasAllTokens(<fold(col)>, lowerUTF8(replaceAll(replaceAll({q:String}, 'İ', 'I'), 'ı', 'i')))
    -- (A text index with a preprocessor would lowercase only the indexed
    -- tokens, ASCII-only with lower(), and not the needles or rows read
    -- without the index.)
    INDEX idx_inputs_text lowerUTF8(replaceAll(replaceAll(ifNull(inputs, ''), 'İ', 'I'), 'ı', 'i')) TYPE text(tokenizer = splitByNonAlpha),
    INDEX idx_outputs_text lowerUTF8(replaceAll(replaceAll(ifNull(outputs, ''), 'İ', 'I'), 'ı', 'i')) TYPE text(tokenizer = splitByNonAlpha),
    INDEX idx_error_text lowerUTF8(replaceAll(replaceAll(ifNull(error, ''), 'İ', 'I'), 'ı', 'i')) TYPE text(tokenizer = splitByNonAlpha)
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(start_time)
ORDER BY (workspace_id, trace_id, run_id, event_time, seq);
