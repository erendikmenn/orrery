-- feedback: scores and annotations on runs, threads and projects.
--
-- Append-only with replace semantics: every create, update or delete writes a
-- complete row with a larger version (a server-assigned seq). Rows with the
-- same sort key collapse to the highest version; is_deleted = 1 marks a
-- delete. Read with FINAL (which also drops deleted rows) or argMax by
-- version. Re-sending the same feedback id with the same version is a no-op.
--
-- An update must rewrite the row under the same sort key and partition, so
-- the writer reads the current row first (by id, via idx_id) and keeps
-- run_id and created_at.
--
-- The sort key does not contain the project: feedback can arrive before its
-- run is ingested (the SDK sends evaluator feedback in the same batches as
-- the runs), so project_id is filled in when it is known at write time (from
-- the request's session_id or the run's identity) and is otherwise resolved
-- through the run at read time.
CREATE TABLE IF NOT EXISTS feedback
(
    workspace_id UUID,
    -- The nil UUID when the feedback does not target a run.
    run_id UUID,
    id UUID,

    -- The target run's project, the thread's project, or the project itself
    -- for project-level feedback (for example experiment summary scores).
    -- NULL when not known at write time (run feedback only).
    project_id Nullable(UUID),

    target Enum8('run' = 1, 'thread' = 2, 'project' = 3),
    trace_id Nullable(UUID),
    run_start_time Nullable(DateTime64(6, 'UTC')),
    thread_id Nullable(String),

    key LowCardinality(String),
    score Nullable(Float64),
    score_is_bool UInt8,
    value Nullable(String),
    comment Nullable(String),
    correction Nullable(String),

    source_type LowCardinality(String),
    source_user_id Nullable(String),
    source_user_name Nullable(String),
    source_metadata Nullable(String),
    source_run_id Nullable(UUID),
    comparative_experiment_id Nullable(UUID),
    feedback_group_id Nullable(UUID),
    feedback_config Nullable(String),
    extra Nullable(String),
    is_error UInt8,

    created_at DateTime64(6, 'UTC'),
    modified_at DateTime64(6, 'UTC'),
    version UInt64,
    is_deleted UInt8,

    INDEX idx_id id TYPE bloom_filter(0.001) GRANULARITY 1,
    INDEX idx_project_id project_id TYPE bloom_filter(0.01) GRANULARITY 1,
    INDEX idx_trace_id trace_id TYPE bloom_filter(0.01) GRANULARITY 1,
    INDEX idx_thread_id thread_id TYPE bloom_filter(0.01) GRANULARITY 1
)
ENGINE = ReplacingMergeTree(version, is_deleted)
PARTITION BY toYYYYMM(created_at)
ORDER BY (workspace_id, run_id, id);
