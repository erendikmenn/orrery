-- feedback_v2: feedback filed under its run's project and start time.
--
-- Replaces the feedback table of 0004, whose sort key (workspace_id, run_id,
-- id) made every feedback filter and every project's feedback statistics
-- read the whole workspace's feedback. Here the sort key starts like the
-- runs table's, (workspace_id, project_id, run_start_time, run_id), so the
-- feedback of a project's runs in a start-time range is one range of the
-- primary key: run queries filtered by feedback, the feedback statistics of
-- a page of runs and of a project read only that range
-- (docs/contracts/data-model.md section 10, docs/benchmarks.md).
--
-- Append-only with replace semantics, as before: every create, update or
-- delete writes a complete row with a larger version (a server-assigned
-- seq); rows with the same sort key collapse to the highest version, and
-- is_deleted = 1 marks a delete. Read with FINAL (which also drops deleted
-- rows). A rewrite keeps the row's sort key and partition: the writer reads
-- the current row first (by id, via idx_id) and keeps its project_id,
-- run_start_time, run_id and created_at.
--
-- Where a row is filed (fixed by its first write):
--   * run feedback: the run's project and identity start time when the run
--     is stored at write time; else the project and start time the client
--     sent (LangSmith's session_id and start_time); else the nil UUID and
--     the Unix epoch (unknown), resolved through the run at read time;
--   * thread and project feedback: the project, and the Unix epoch.
CREATE TABLE IF NOT EXISTS feedback_v2
(
    workspace_id UUID,
    -- The nil UUID when the project is not known.
    project_id UUID,
    -- The target run's start time; the Unix epoch when not known and for
    -- thread and project feedback.
    run_start_time DateTime64(6, 'UTC'),
    -- The nil UUID when the feedback does not target a run.
    run_id UUID,
    id UUID,

    target Enum8('run' = 1, 'thread' = 2, 'project' = 3),
    trace_id Nullable(UUID),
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

    -- Lookups by id, run, trace or thread without the sort-key prefix.
    INDEX idx_id id TYPE bloom_filter(0.001) GRANULARITY 1,
    INDEX idx_run_id run_id TYPE bloom_filter(0.001) GRANULARITY 1,
    INDEX idx_trace_id trace_id TYPE bloom_filter(0.01) GRANULARITY 1,
    INDEX idx_thread_id thread_id TYPE bloom_filter(0.01) GRANULARITY 1
)
ENGINE = ReplacingMergeTree(version, is_deleted)
PARTITION BY toYYYYMM(run_start_time)
ORDER BY (workspace_id, project_id, run_start_time, run_id, id);

-- The current feedback of 0004's table (FINAL: the newest version of each
-- id, deletes dropped), filed where its latest version says. Running it
-- again writes the same rows (same sort key and version), which collapse,
-- so a migration that failed after this statement can be run again.
INSERT INTO feedback_v2
SELECT
    workspace_id,
    ifNull(project_id, toUUID('00000000-0000-0000-0000-000000000000')),
    ifNull(run_start_time, toDateTime64(0, 6, 'UTC')),
    run_id,
    id,
    target,
    trace_id,
    thread_id,
    key,
    score,
    score_is_bool,
    value,
    comment,
    correction,
    source_type,
    source_user_id,
    source_user_name,
    source_metadata,
    source_run_id,
    comparative_experiment_id,
    feedback_group_id,
    feedback_config,
    extra,
    is_error,
    created_at,
    modified_at,
    version,
    is_deleted
FROM feedback FINAL;
