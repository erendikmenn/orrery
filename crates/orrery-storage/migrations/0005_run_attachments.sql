-- run_attachments: files attached to runs (LangSmith multipart attachment
-- parts). The bytes always live in the blob store; this table keeps one row
-- per (run, attachment name). Unlike run fields, attachments from different
-- events are a union by name: a later upload of the same name replaces the
-- earlier one (highest seq wins).
CREATE TABLE IF NOT EXISTS run_attachments
(
    workspace_id UUID,
    project_id UUID,
    trace_id UUID,
    run_id UUID,
    start_time DateTime64(6, 'UTC'),
    name String,

    content_type LowCardinality(String),
    size_bytes UInt64,
    blake3 FixedString(64),
    blob_key String,
    seq UInt64,
    received_at DateTime64(6, 'UTC')
)
ENGINE = ReplacingMergeTree(seq)
PARTITION BY toYYYYMM(start_time)
ORDER BY (workspace_id, trace_id, run_id, name);
