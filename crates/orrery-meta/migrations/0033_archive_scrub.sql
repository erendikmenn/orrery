-- The archive scrub's progress (ADR 0034). `archive_scrub_cursors` is the
-- last unix hour the scrub finished for a workspace; `archive_scrub_tombstones`
-- the tombstones whose listed hours it has processed.
CREATE TABLE archive_scrub_cursors (
    workspace_id uuid PRIMARY KEY REFERENCES workspaces (id) ON DELETE CASCADE,
    last_hour bigint NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE archive_scrub_tombstones (
    workspace_id uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    tombstone text NOT NULL,
    PRIMARY KEY (workspace_id, tombstone)
);
