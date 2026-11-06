-- F-DEL row 3: deleting an experiment cancels its queued work. Dataset rules
-- set experiment_id on jobs the runner does not own, and those stayed queued
-- until a worker leased and failed them.
CREATE OR REPLACE FUNCTION fence_deleted_project() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE evaluator_rules SET enabled = false, updated_at = clock_timestamp()
        WHERE workspace_id = NEW.workspace_id AND project_id = NEW.id;
    UPDATE jobs SET status = 'cancelled', last_error = 'project_deleted',
        finished_at = clock_timestamp(), updated_at = clock_timestamp()
        WHERE workspace_id = NEW.workspace_id AND status = 'queued'
          AND rule_id IN (SELECT id FROM evaluator_rules
              WHERE workspace_id = NEW.workspace_id AND project_id = NEW.id);
    UPDATE experiment_runners SET state = 'cancelled', finished_at = clock_timestamp()
        WHERE workspace_id = NEW.workspace_id AND project_id = NEW.id AND state = 'running';
    PERFORM cancel_deleted_experiment_jobs(NEW.workspace_id, NEW.id);
    UPDATE jobs SET status = 'cancelled', last_error = 'project_deleted',
        finished_at = clock_timestamp(), updated_at = clock_timestamp()
        WHERE workspace_id = NEW.workspace_id AND experiment_id = NEW.id AND status = 'queued';
    UPDATE jobs SET experiment_id = NULL WHERE workspace_id = NEW.workspace_id
        AND experiment_id = NEW.id;
    RETURN NULL;
END;
$$;
