-- Rule and experiment statistics read job_audit, whose receipts branch
-- groups compacted receipts by status and priority (rules) or by kind and
-- status (experiments). Covering those columns keeps that branch an
-- index-only read, as jobs_rule_status_idx and jobs_experiment_progress_idx do
-- for live jobs (ADR 0033, gate G4). The replaced indexes are strict
-- prefixes of these, so a binary of the previous schema plans the same
-- reads on them.
CREATE INDEX job_receipts_rule_stats_idx
    ON job_receipts (workspace_id, origin_rule_id, status, priority) WHERE compacted;
DROP INDEX job_receipts_rule_idx;
CREATE INDEX job_receipts_experiment_stats_idx
    ON job_receipts (workspace_id, origin_experiment_id, runner_owned, kind, status)
    WHERE compacted;
DROP INDEX job_receipts_experiment_idx;
