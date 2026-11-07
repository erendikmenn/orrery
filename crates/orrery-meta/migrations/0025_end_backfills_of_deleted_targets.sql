-- F-DEL rows 1 and 5: a target's deletion ends its rules' running backfills.
-- A disabled rule is never scanned, so such a backfill stayed `running`
-- forever. `done` with a reason means the range was not fully scanned;
-- `status` keeps its two values for generated clients.
ALTER TABLE evaluator_rules
    ADD COLUMN backfill_stop_reason text CHECK (backfill_stop_reason IN ('target_deleted'));

CREATE OR REPLACE FUNCTION fence_deleted_project() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE evaluator_rules SET enabled = false, updated_at = clock_timestamp(),
        backfill_stop_reason = CASE WHEN backfill_status = 'running'
            THEN 'target_deleted' ELSE backfill_stop_reason END,
        backfill_finished_at = CASE WHEN backfill_status = 'running'
            THEN clock_timestamp() ELSE backfill_finished_at END,
        backfill_status = CASE WHEN backfill_status = 'running'
            THEN 'done' ELSE backfill_status END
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
    UPDATE experiment_runners SET exhausted = true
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

-- Starting a backfill stamps backfill_started_at, on every binary. It is an
-- admission like enabling a rule: it serializes with the target's deletion
-- the same way, answers with the same constraints, and clears the old reason.
CREATE FUNCTION check_rule_backfill() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.project_id IS NOT NULL THEN
        PERFORM 1 FROM projects WHERE id = NEW.project_id
            AND workspace_id = NEW.workspace_id AND deleted_at IS NULL FOR SHARE;
        IF NOT FOUND THEN RAISE EXCEPTION 'project is deleted' USING ERRCODE = '23503',
            CONSTRAINT = 'evaluator_rules_project_id_workspace_id_fkey'; END IF;
    END IF;
    IF NEW.dataset_id IS NOT NULL THEN
        PERFORM 1 FROM datasets WHERE id = NEW.dataset_id
            AND workspace_id = NEW.workspace_id AND deleted_at IS NULL FOR SHARE;
        IF NOT FOUND THEN RAISE EXCEPTION 'dataset is deleted' USING ERRCODE = '23503',
            CONSTRAINT = 'evaluator_rules_dataset_id_workspace_id_fkey'; END IF;
    END IF;
    NEW.backfill_stop_reason := NULL;
    RETURN NEW;
END;
$$;
CREATE TRIGGER rule_backfill_fence BEFORE UPDATE OF backfill_started_at ON evaluator_rules
    FOR EACH ROW EXECUTE FUNCTION check_rule_backfill();

-- Targets tombstoned before this migration.
UPDATE evaluator_rules r SET backfill_status = 'done',
    backfill_finished_at = clock_timestamp(), backfill_stop_reason = 'target_deleted'
    WHERE r.backfill_status = 'running' AND (
        EXISTS (SELECT 1 FROM projects p WHERE p.id = r.project_id
            AND p.workspace_id = r.workspace_id AND p.deleted_at IS NOT NULL)
        OR EXISTS (SELECT 1 FROM datasets d WHERE d.id = r.dataset_id
            AND d.workspace_id = r.workspace_id AND d.deleted_at IS NOT NULL));
