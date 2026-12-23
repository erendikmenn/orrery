-- Edited steps that an agent is run again from (ADR 0045).
--
-- Not to be confused with a replay of the raw archive: here a person changed
-- one step of a trace, and the `orrery-replay` helper runs the agent again
-- from it. Written once and never changed.
--
-- `edit` is customer content, kept as JSON text so that numbers and text come
-- back as they were sent (ADR 0024); the deletion pass of its trace removes the
-- row, and so does the erasure of its workspace.
--
-- Additive only, so the previous release's processes keep working on this
-- schema during a roll (ADR 0038): they neither read nor write the table. A
-- deletion pass one of them runs leaves the rows of its traces, which the pass
-- that follows an hour later removes.

CREATE TABLE agent_replays (
    id uuid PRIMARY KEY,
    workspace_id uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    trace_id uuid NOT NULL,
    -- The edited step.
    run_id uuid NOT NULL,
    -- Which side of it was changed, and what it was changed to.
    edited text NOT NULL CHECK (edited IN ('inputs', 'outputs')),
    edit text NOT NULL CHECK (edit IS JSON OBJECT),
    -- Where the new traces go.
    project_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (project_id, workspace_id) REFERENCES projects (id, workspace_id) ON DELETE CASCADE
);

CREATE INDEX agent_replays_trace_idx
    ON agent_replays (workspace_id, trace_id, created_at DESC, id DESC);
