-- The runs of deleted traces (ADR 0034): the fence for writes that name a run
-- without its trace (run-only feedback), once the rows that resolved the run are
-- gone. The deletion pass writes them; `deleted_traces` stays the live fence.
CREATE TABLE deleted_runs (
    workspace_id uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    run_id uuid NOT NULL,
    deleted_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (workspace_id, run_id)
);
