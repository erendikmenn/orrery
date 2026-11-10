-- F-DEL row 6: `progress.stop_reason` says the dataset's deletion stopped an
-- experiment, however it ended. It was derived from items abandoned without a
-- job, so an experiment whose items were all queued, or one cancelled before
-- the next tick, stopped for that reason and did not say so. The fence runs
-- for every binary and in one transaction with the deletion.
ALTER TABLE experiment_runners
    ADD COLUMN stop_reason text CHECK (stop_reason IN ('dataset_deleted'));

CREATE OR REPLACE FUNCTION fence_deleted_dataset() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE evaluator_rules SET enabled = false, updated_at = clock_timestamp(),
        backfill_stop_reason = CASE WHEN backfill_status = 'running'
            THEN 'target_deleted' ELSE backfill_stop_reason END,
        backfill_finished_at = CASE WHEN backfill_status = 'running'
            THEN clock_timestamp() ELSE backfill_finished_at END,
        backfill_status = CASE WHEN backfill_status = 'running'
            THEN 'done' ELSE backfill_status END
        WHERE workspace_id = NEW.workspace_id AND dataset_id = NEW.id;
    UPDATE jobs SET status = 'cancelled', last_error = 'dataset_deleted',
        finished_at = clock_timestamp(), updated_at = clock_timestamp()
        WHERE workspace_id = NEW.workspace_id AND status = 'queued'
          AND rule_id IN (SELECT id FROM evaluator_rules
              WHERE workspace_id = NEW.workspace_id AND dataset_id = NEW.id);
    UPDATE experiment_runners SET exhausted = true,
        stop_reason = CASE WHEN state = 'running' THEN 'dataset_deleted' ELSE stop_reason END
        WHERE workspace_id = NEW.workspace_id AND dataset_id = NEW.id;
    UPDATE jobs SET status = 'failed', last_error = 'dataset_deleted',
        finished_at = clock_timestamp(), updated_at = clock_timestamp()
        WHERE workspace_id = NEW.workspace_id AND status = 'queued' AND runner_owned
          AND kind = 'run_experiment_target'
          AND experiment_id IN (SELECT project_id FROM experiment_runners
              WHERE workspace_id = NEW.workspace_id AND dataset_id = NEW.id);
    RETURN NULL;
END;
$$;

-- Experiments that were running when their dataset was deleted before this
-- migration: still running, or ended at or after the deletion.
UPDATE experiment_runners r SET stop_reason = 'dataset_deleted'
    FROM datasets d
    WHERE d.id = r.dataset_id AND d.workspace_id = r.workspace_id
      AND d.deleted_at IS NOT NULL
      AND (r.state = 'running' OR r.finished_at >= d.deleted_at);
