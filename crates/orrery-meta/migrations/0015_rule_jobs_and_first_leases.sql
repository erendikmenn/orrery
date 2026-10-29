-- The jobs of evaluator rules and the first lease of a job
-- (docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md).
-- orrery-queue issues every statement on these.

-- A rule's job counts by status and priority (its statistics, and the
-- backfill's queue depth), from the index alone.
CREATE INDEX jobs_rule_status_idx ON jobs (workspace_id, rule_id, status, priority)
    WHERE rule_id IS NOT NULL;
-- A rule's latest failure.
CREATE INDEX jobs_rule_failed_idx ON jobs (workspace_id, rule_id, finished_at DESC)
    WHERE rule_id IS NOT NULL AND status = 'failed';

-- When the job was first leased, set by its first lease and kept: an
-- evaluator run starts then, whichever attempt writes it, so every
-- attempt names the same run identity.
ALTER TABLE jobs ADD COLUMN first_leased_at timestamptz;
UPDATE jobs SET first_leased_at = created_at WHERE attempts > 0;
ALTER TABLE jobs ADD CONSTRAINT jobs_first_leased_check
    CHECK ((attempts = 0) = (first_leased_at IS NULL));
