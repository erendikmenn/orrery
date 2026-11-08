-- The trace a job may write, kept with its receipt (ADR 0034): a trace deletion
-- cascades to a feedback's source run only when that run is the trace of a real
-- job, however old the job. Member keys can set `source_run_id` to anything.
ALTER TABLE job_receipts ADD COLUMN trace_id uuid;
UPDATE job_receipts r SET trace_id = (j.grants #>> '{trace,trace_id}')::uuid
    FROM jobs j WHERE j.id = r.job_id AND j.grants #>> '{trace,trace_id}' IS NOT NULL;
CREATE INDEX job_receipts_trace_idx ON job_receipts (workspace_id, trace_id)
    WHERE trace_id IS NOT NULL;

CREATE OR REPLACE FUNCTION claim_job_receipt() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO job_receipts (workspace_id, idempotency_key, job_id, trace_id)
        VALUES (NEW.workspace_id, NEW.idempotency_key, NEW.id,
                (NEW.grants #>> '{trace,trace_id}')::uuid)
        ON CONFLICT (workspace_id, idempotency_key) DO NOTHING;
    IF NOT FOUND THEN RETURN NULL; END IF;
    RETURN NEW;
END;
$$;
