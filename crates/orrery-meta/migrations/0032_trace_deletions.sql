-- Trace deletion (ADR 0034). `deleted_traces` is the live fence: every
-- ingest process and feedback writer drops writes for a trace id here,
-- workspace-wide, however the trace's project is later named.
-- `trace_deletions` tracks each delete request: its asynchronous physical
-- removal and its status.
CREATE TABLE deleted_traces (
    workspace_id uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    trace_id uuid NOT NULL,
    project_id uuid,
    deleted_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (workspace_id, trace_id)
);

CREATE TABLE trace_deletions (
    id uuid PRIMARY KEY,
    workspace_id uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    project_id uuid,
    trace_ids uuid[] NOT NULL,
    status text NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'done', 'failed')),
    requested_by text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- When the next pass may run: after the settle delay, then once more an
    -- hour after the first pass (rows a ClickHouse retry delayed).
    next_pass_at timestamptz NOT NULL,
    passes smallint NOT NULL DEFAULT 0,
    finished_at timestamptz,
    last_error text
);

CREATE INDEX trace_deletions_workspace_idx
    ON trace_deletions (workspace_id, created_at DESC);
CREATE INDEX trace_deletions_due_idx
    ON trace_deletions (next_pass_at) WHERE status = 'pending';
