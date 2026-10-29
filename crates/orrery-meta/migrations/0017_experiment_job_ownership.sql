-- Runner ownership must survive deletion of a rule: jobs.rule_id is an
-- ON DELETE SET NULL foreign key, so a null rule id cannot identify a
-- direct experiment job. Existing jobs predate the runner implementation.
ALTER TABLE jobs ADD COLUMN runner_owned boolean NOT NULL DEFAULT false;
ALTER TABLE jobs ADD CONSTRAINT jobs_runner_origin_check CHECK (NOT runner_owned OR rule_id IS NULL);
DROP INDEX jobs_experiment_progress_idx;
CREATE INDEX jobs_experiment_progress_idx ON jobs (workspace_id, experiment_id, kind, status)
    WHERE experiment_id IS NOT NULL AND runner_owned;
