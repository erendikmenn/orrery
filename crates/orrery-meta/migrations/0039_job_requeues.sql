-- Attempts are consumed only by a job's own failures (ADR 0039, decision K3).
--
-- `attempts` keeps its meaning: the leases a job has had, which fence a lease
-- (the lease epoch, monotonic). `requeues` counts the leases that ended because
-- orrery could not answer (a worker reporting orrery unavailable or
-- unreachable, a lease that expired under a Postgres restart): they consume
-- no attempt, so the attempts counted against `max_attempts` are
-- `attempts - requeues`. `renewed_at` is when the lease was taken or last
-- extended; the reaper compares it with the server's start to tell an expiry
-- under a Postgres restart from a worker that went away.
--
-- Additive only, so the previous release's processes keep working on this
-- schema during a roll (ADR 0038): they never write `requeues`, which keeps
-- the check below true, and they read only the columns they knew.

ALTER TABLE jobs
    ADD COLUMN requeues integer NOT NULL DEFAULT 0 CHECK (requeues >= 0),
    ADD COLUMN renewed_at timestamptz;

-- Every existing row has requeues = 0 <= attempts, so the constraint skips the
-- scan of a large jobs table (NOT VALID) and still checks every later write.
ALTER TABLE jobs ADD CONSTRAINT jobs_requeues_within_leases
    CHECK (requeues <= attempts) NOT VALID;
