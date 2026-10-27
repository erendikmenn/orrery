-- The job queue (docs/architecture.md section 9; ADR 0004). Implemented by
-- orrery-queue; Python workers reach it only through the worker API.
--
-- Lease (one transaction): pick the job_groups row with the oldest
-- last_leased_at that has eligible work (FOR UPDATE SKIP LOCKED), take up to
-- n eligible jobs of that group ordered by (priority, run_after, id)
-- (FOR UPDATE SKIP LOCKED), debit each job's rate-limit buckets (deferring
-- jobs whose bucket is empty by moving run_after), then mark the rest leased
-- with locked_by / locked_until and bump the group's last_leased_at.

-- Fairness groups, served round-robin by last_leased_at. Every job belongs
-- to one: enqueue upserts the group row in the same transaction
-- (INSERT ... ON CONFLICT DO NOTHING), and the foreign key on jobs makes a
-- job without a group impossible (the lease starts from the groups, so such
-- a job would stay queued forever).
CREATE TABLE job_groups (
    fairness_key text PRIMARY KEY CHECK (fairness_key <> ''),
    workspace_id uuid REFERENCES workspaces (id) ON DELETE CASCADE,
    last_leased_at timestamptz NOT NULL DEFAULT '-infinity'
);

CREATE TABLE jobs (
    id uuid PRIMARY KEY DEFAULT uuidv7(),
    -- The tenant the job works for.
    workspace_id uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    -- What to do, for example evaluate_run or run_experiment_target.
    kind text NOT NULL CHECK (kind ~ '^[a-z][a-z0-9_]*$'),
    payload jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(payload) = 'object'),
    status text NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'leased', 'succeeded', 'failed', 'cancelled')),
    -- 0 interactive and online rules, 1 experiments, 2 backfills.
    priority smallint NOT NULL DEFAULT 1 CHECK (priority BETWEEN 0 AND 2),
    -- Round-robin fairness group (the workspace id by default).
    fairness_key text NOT NULL REFERENCES job_groups (fairness_key),
    -- Provider keys of the rate-limit buckets this job draws from, for
    -- example 'cred:<credential id>' (requests) and
    -- 'cred:<credential id>:model:<model>' (tokens).
    rate_limit_keys text[] NOT NULL DEFAULT '{}',
    -- Estimated tokens, debited from token buckets at lease time and
    -- corrected with the actual usage on completion.
    estimated_units integer NOT NULL DEFAULT 1 CHECK (estimated_units >= 0),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    max_attempts integer NOT NULL DEFAULT 5 CHECK (max_attempts > 0),
    run_after timestamptz NOT NULL DEFAULT now(),
    locked_by text,
    locked_until timestamptz,
    -- Makes enqueueing idempotent (INSERT ... ON CONFLICT DO NOTHING); results
    -- written by the job use ids derived from it.
    idempotency_key text NOT NULL CHECK (idempotency_key <> ''),
    last_error text,
    result jsonb,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    UNIQUE (workspace_id, idempotency_key),
    CHECK ((status = 'leased') = (locked_by IS NOT NULL AND locked_until IS NOT NULL)),
    CHECK ((status IN ('succeeded', 'failed', 'cancelled')) = (finished_at IS NOT NULL))
);

-- The lease scan: eligible queued jobs of one group in priority and age order.
CREATE INDEX jobs_lease_idx ON jobs (fairness_key, priority, run_after, id) WHERE status = 'queued';
-- The reaper: expired leases.
CREATE INDEX jobs_expired_lease_idx ON jobs (locked_until) WHERE status = 'leased';
-- Listing and monitoring.
CREATE INDEX jobs_workspace_idx ON jobs (workspace_id, status, created_at);

-- Token buckets, refilled lazily: at use, tokens = least(capacity,
-- tokens + refill_per_second * (now() - updated_at)). Tokens may go negative
-- when actual usage exceeds the estimate (debt is paid back by refills).
CREATE TABLE rate_limit_buckets (
    key text PRIMARY KEY CHECK (key <> ''),
    workspace_id uuid REFERENCES workspaces (id) ON DELETE CASCADE,
    capacity double precision NOT NULL CHECK (capacity > 0),
    refill_per_second double precision NOT NULL CHECK (refill_per_second >= 0),
    tokens double precision NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (tokens <= capacity)
);
