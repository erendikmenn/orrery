-- Receipts outlive detail, but never the workspace. No customer payload or
-- grants are copied here. N-1 may use this schema only before compaction.
CREATE TABLE job_receipts (
    workspace_id uuid NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    idempotency_key text NOT NULL,
    job_id uuid NOT NULL UNIQUE,
    compacted boolean NOT NULL DEFAULT false,
    kind text,
    status text CHECK (status IN ('succeeded', 'failed', 'cancelled')),
    priority smallint,
    runner_owned boolean,
    origin_rule_id uuid,
    origin_experiment_id uuid,
    prompt_tokens bigint,
    completion_tokens bigint,
    llm_calls bigint,
    created_at timestamptz,
    finished_at timestamptz,
    PRIMARY KEY (workspace_id, idempotency_key)
);
INSERT INTO job_receipts (workspace_id, idempotency_key, job_id)
    SELECT workspace_id, idempotency_key, id FROM jobs;

CREATE FUNCTION claim_job_receipt() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO job_receipts (workspace_id, idempotency_key, job_id)
        VALUES (NEW.workspace_id, NEW.idempotency_key, NEW.id)
        ON CONFLICT (workspace_id, idempotency_key) DO NOTHING;
    IF NOT FOUND THEN RETURN NULL; END IF;
    RETURN NEW;
END;
$$;
-- Alphabetically precedes job_admission_fence: an existing receipt resolves
-- before a duplicate request's dependencies are checked again.
CREATE TRIGGER a_job_receipt BEFORE INSERT ON jobs
    FOR EACH ROW EXECUTE FUNCTION claim_job_receipt();
CREATE INDEX jobs_retention_idx ON jobs (finished_at, id)
    WHERE status IN ('succeeded', 'failed', 'cancelled');
CREATE INDEX job_receipts_experiment_idx
    ON job_receipts (workspace_id, origin_experiment_id) WHERE compacted;
CREATE INDEX job_receipts_rule_idx
    ON job_receipts (workspace_id, origin_rule_id) WHERE compacted;

-- One statement sees each detail/receipt transition atomically, without
-- double-counting. Live association reads remain scoped by the API.
CREATE VIEW job_audit AS
    SELECT workspace_id, kind, status, priority, runner_owned, rule_id,
        experiment_id, prompt_tokens, completion_tokens, llm_calls FROM jobs
    UNION ALL
    SELECT workspace_id, kind, status, priority, runner_owned, origin_rule_id,
        origin_experiment_id, prompt_tokens, completion_tokens, llm_calls
        FROM job_receipts WHERE compacted;
