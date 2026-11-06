-- D5: a running runner is live configuration. Terminal history releases
-- the reference; retry reacquires it atomically with the state transition.
-- NOT VALID permits upgrades over historical dangling targets created by
-- older binaries. New/changed rows and credential deletions are fenced by
-- the FK immediately, without rewriting or erasing historical targets.
ALTER TABLE experiment_runners ADD COLUMN live_credential_id uuid
    GENERATED ALWAYS AS (
        CASE WHEN state = 'running'
            THEN (target::jsonb ->> 'provider_credential_id')::uuid
            ELSE NULL
        END
    ) STORED;
ALTER TABLE experiment_runners ADD CONSTRAINT runner_credential_in_use
    FOREIGN KEY (live_credential_id, workspace_id)
    REFERENCES provider_credentials (id, workspace_id) NOT VALID;
