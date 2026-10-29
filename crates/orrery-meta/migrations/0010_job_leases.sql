-- Leases, grants, usage and rate-limit accounting of the job queue
-- (docs/architecture.md section 9; docs/adr/0013 and docs/adr/0014).
-- orrery-queue issues every statement on these columns.

-- The current lease's job key: the SHA-256 of its secret, set by the
-- statement that marks the job leased and cleared when the lease ends. A
-- presented job key is checked against it (with the attempt number and
-- locked_until), so a key works exactly while its lease is current.
ALTER TABLE jobs ADD COLUMN lease_key_sha256 bytea
    CHECK (octet_length(lease_key_sha256) = 32);
ALTER TABLE jobs ADD CONSTRAINT jobs_lease_key_check
    CHECK ((status = 'leased') = (lease_key_sha256 IS NOT NULL));

-- What the job's key allows (orrery_core::job::JobGrants), set at enqueue.
ALTER TABLE jobs ADD COLUMN grants jsonb NOT NULL DEFAULT '{}'
    CHECK (jsonb_typeof(grants) = 'object');

-- Whether the current lease still holds the reservation it took from the
-- job's rate-limit buckets (one request, estimated_units tokens) that no
-- LLM call has used yet: the first call through the proxy uses it, and it
-- is given back when the lease ends unused.
ALTER TABLE jobs ADD COLUMN lease_reserved boolean NOT NULL DEFAULT false;
ALTER TABLE jobs ADD CONSTRAINT jobs_lease_reserved_check
    CHECK (NOT lease_reserved OR status = 'leased');

-- What the job's LLM calls through the proxy used, over all attempts.
ALTER TABLE jobs ADD COLUMN prompt_tokens bigint NOT NULL DEFAULT 0 CHECK (prompt_tokens >= 0);
ALTER TABLE jobs ADD COLUMN completion_tokens bigint NOT NULL DEFAULT 0
    CHECK (completion_tokens >= 0);
ALTER TABLE jobs ADD COLUMN llm_calls integer NOT NULL DEFAULT 0 CHECK (llm_calls >= 0);

-- The evaluator rule or experiment a job belongs to, for listing. A job
-- outlives them: deleting one clears the reference only.
ALTER TABLE jobs ADD COLUMN rule_id uuid;
ALTER TABLE jobs ADD COLUMN experiment_id uuid;
ALTER TABLE jobs ADD CONSTRAINT jobs_rule_fkey FOREIGN KEY (rule_id, workspace_id)
    REFERENCES evaluator_rules (id, workspace_id) ON DELETE SET NULL (rule_id);
ALTER TABLE jobs ADD CONSTRAINT jobs_experiment_fkey FOREIGN KEY (experiment_id, workspace_id)
    REFERENCES projects (id, workspace_id) ON DELETE SET NULL (experiment_id);

-- Lists, newest first, optionally by rule or experiment (status filters
-- use jobs_workspace_idx).
CREATE INDEX jobs_list_idx ON jobs (workspace_id, created_at DESC, id DESC);
CREATE INDEX jobs_rule_idx ON jobs (workspace_id, rule_id, created_at DESC, id DESC)
    WHERE rule_id IS NOT NULL;
CREATE INDEX jobs_experiment_idx ON jobs (workspace_id, experiment_id, created_at DESC, id DESC)
    WHERE experiment_id IS NOT NULL;
-- The next time a deferred job becomes eligible, so an idle lease sleeps
-- until then instead of polling.
CREATE INDEX jobs_run_after_idx ON jobs (run_after) WHERE status = 'queued';

-- What a bucket counts: calls (each takes one) or tokens (a call takes
-- the job's estimate, corrected with its usage).
ALTER TABLE rate_limit_buckets ADD COLUMN unit text NOT NULL DEFAULT 'requests'
    CHECK (unit IN ('requests', 'tokens'));

-- Wakes the leases waiting for work of a kind: a job that becomes
-- eligible now (inserted, retried, released) notifies 'orrery_jobs' with
-- its kind. Postgres delivers one notification per channel and payload
-- per transaction, so a bulk enqueue is one wake-up per kind. Jobs queued
-- for later (backoff, rate limits) do not notify; a waiting lease sleeps
-- until the earliest run_after instead.
CREATE FUNCTION notify_eligible_job() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_notify('orrery_jobs', NEW.kind);
    RETURN NULL;
END;
$$;

CREATE TRIGGER jobs_eligible_notify
    AFTER INSERT OR UPDATE OF status, run_after ON jobs
    FOR EACH ROW
    WHEN (NEW.status = 'queued' AND NEW.run_after <= now())
    EXECUTE FUNCTION notify_eligible_job();
