-- Archive hours the scrub could not finish (ADR 0034): a record failed the gate
-- or a segment could not be read. The cursor moves on; these hours are visited
-- again on every pass until a pass finishes them.
CREATE TABLE archive_scrub_retries (
    workspace_id uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    hour bigint NOT NULL,
    PRIMARY KEY (workspace_id, hour)
);
