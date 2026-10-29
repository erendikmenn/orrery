-- D24: mutable associations may be cleared, immutable provenance may not.
ALTER TABLE jobs ADD COLUMN origin_rule_id uuid;
ALTER TABLE jobs ADD COLUMN origin_experiment_id uuid;
UPDATE jobs SET origin_rule_id = rule_id, origin_experiment_id = experiment_id;

CREATE FUNCTION job_dependency_error(j jobs) RETURNS text
LANGUAGE plpgsql STABLE AS $$
DECLARE r evaluator_rules; p projects;
BEGIN
    IF j.origin_rule_id IS NOT NULL THEN
        SELECT * INTO r FROM evaluator_rules
            WHERE id = j.origin_rule_id AND workspace_id = j.workspace_id;
        IF NOT FOUND THEN RETURN 'rule_deleted'; END IF;
        IF r.project_id IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM projects WHERE id = r.project_id
                AND workspace_id = j.workspace_id AND deleted_at IS NULL
        ) THEN RETURN 'project_deleted'; END IF;
        IF r.dataset_id IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM datasets WHERE id = r.dataset_id
                AND workspace_id = j.workspace_id AND deleted_at IS NULL
        ) THEN RETURN 'dataset_deleted'; END IF;
    END IF;
    IF j.origin_experiment_id IS NOT NULL THEN
        SELECT * INTO p FROM projects WHERE id = j.origin_experiment_id
            AND workspace_id = j.workspace_id AND deleted_at IS NULL;
        IF NOT FOUND THEN RETURN 'project_deleted'; END IF;
        IF p.reference_dataset_id IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM datasets WHERE id = p.reference_dataset_id
                AND workspace_id = j.workspace_id AND deleted_at IS NULL
        ) THEN RETURN 'dataset_deleted'; END IF;
    END IF;
    RETURN NULL;
END;
$$;

CREATE FUNCTION admit_job_dependencies() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE r evaluator_rules; p projects; reason text;
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF NEW.origin_rule_id IS DISTINCT FROM OLD.origin_rule_id
            OR NEW.origin_experiment_id IS DISTINCT FROM OLD.origin_experiment_id THEN
            RAISE EXCEPTION 'immutable job provenance' USING ERRCODE = '23514';
        END IF;
        RETURN NEW;
    END IF;
    NEW.origin_rule_id := NEW.rule_id;
    NEW.origin_experiment_id := NEW.experiment_id;
    IF EXISTS (SELECT 1 FROM jobs WHERE workspace_id = NEW.workspace_id
        AND idempotency_key = NEW.idempotency_key) THEN RETURN NEW; END IF;
    IF NEW.rule_id IS NOT NULL THEN
        SELECT * INTO r FROM evaluator_rules WHERE id = NEW.rule_id
            AND workspace_id = NEW.workspace_id FOR SHARE;
        IF NOT FOUND THEN reason := 'rule_deleted'; END IF;
        IF r.project_id IS NOT NULL THEN
            PERFORM 1 FROM projects WHERE id = r.project_id
                AND workspace_id = NEW.workspace_id AND deleted_at IS NULL FOR SHARE;
            IF NOT FOUND THEN reason := 'dependency_deleted'; END IF;
        END IF;
        IF r.dataset_id IS NOT NULL THEN
            PERFORM 1 FROM datasets WHERE id = r.dataset_id
                AND workspace_id = NEW.workspace_id AND deleted_at IS NULL FOR SHARE;
            IF NOT FOUND THEN reason := 'dependency_deleted'; END IF;
        END IF;
    END IF;
    IF NEW.experiment_id IS NOT NULL THEN
        SELECT * INTO p FROM projects WHERE id = NEW.experiment_id
            AND workspace_id = NEW.workspace_id AND deleted_at IS NULL FOR SHARE;
        IF NOT FOUND THEN reason := 'project_deleted'; END IF;
        IF p.reference_dataset_id IS NOT NULL THEN
            PERFORM 1 FROM datasets WHERE id = p.reference_dataset_id
                AND workspace_id = NEW.workspace_id AND deleted_at IS NULL FOR SHARE;
            IF NOT FOUND THEN reason := 'dependency_deleted'; END IF;
        END IF;
    END IF;
    reason := coalesce(reason, job_dependency_error(NEW));
    IF reason IS NOT NULL THEN
        RAISE EXCEPTION 'job dependency is deleted' USING ERRCODE = '23503',
            CONSTRAINT = 'job_live_dependency';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER job_admission_fence BEFORE INSERT OR UPDATE OF origin_rule_id, origin_experiment_id
    ON jobs FOR EACH ROW EXECUTE FUNCTION admit_job_dependencies();

-- Match lease cancellation's reservation refund. Locks follow job then
-- bucket-key order. Transaction conflicts roll back the entire deletion.
CREATE FUNCTION cancel_deleted_experiment_jobs(workspace uuid, project uuid) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE j jobs; bucket text;
BEGIN
    FOR j IN SELECT * FROM jobs WHERE workspace_id = workspace
        AND experiment_id = project AND runner_owned AND status IN ('queued', 'leased')
        ORDER BY id FOR UPDATE
    LOOP
        IF j.lease_reserved THEN
            FOR bucket IN SELECT unnest(j.rate_limit_keys) ORDER BY 1 LOOP
                UPDATE rate_limit_buckets SET tokens = least(capacity,
                    tokens + greatest(0, extract(epoch FROM (clock_timestamp() - updated_at))) * refill_per_second
                    + CASE WHEN unit = 'tokens' THEN j.estimated_units ELSE 1 END),
                    updated_at = clock_timestamp() WHERE key = bucket;
            END LOOP;
        END IF;
        UPDATE jobs SET status = 'cancelled', last_error = 'project_deleted',
            locked_by = NULL, locked_until = NULL, lease_key_sha256 = NULL,
            lease_reserved = false, finished_at = clock_timestamp(), updated_at = clock_timestamp()
            WHERE id = j.id;
    END LOOP;
END;
$$;

CREATE FUNCTION fence_deleted_project() RETURNS trigger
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
    UPDATE jobs SET experiment_id = NULL WHERE workspace_id = NEW.workspace_id
        AND experiment_id = NEW.id;
    RETURN NULL;
END;
$$;
CREATE TRIGGER project_deletion_fence AFTER UPDATE OF deleted_at ON projects
    FOR EACH ROW WHEN (OLD.deleted_at IS NULL AND NEW.deleted_at IS NOT NULL)
    EXECUTE FUNCTION fence_deleted_project();

CREATE FUNCTION fence_deleted_dataset() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE evaluator_rules SET enabled = false, updated_at = clock_timestamp()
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
CREATE TRIGGER dataset_deletion_fence AFTER UPDATE OF deleted_at ON datasets
    FOR EACH ROW WHEN (OLD.deleted_at IS NULL AND NEW.deleted_at IS NOT NULL)
    EXECUTE FUNCTION fence_deleted_dataset();

CREATE FUNCTION check_rule_dependencies() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    -- Tombstoning a dependency disables its historical rules in place.
    IF TG_OP = 'UPDATE' AND NOT NEW.enabled
        AND NEW.project_id IS NOT DISTINCT FROM OLD.project_id
        AND NEW.dataset_id IS NOT DISTINCT FROM OLD.dataset_id THEN RETURN NEW; END IF;
    PERFORM 1 FROM evaluators WHERE id = NEW.evaluator_id
        AND workspace_id = NEW.workspace_id AND deleted_at IS NULL FOR SHARE;
    IF NOT FOUND THEN RAISE EXCEPTION 'evaluator is deleted' USING ERRCODE = '23503',
            CONSTRAINT = 'evaluator_rules_evaluator_id_workspace_id_fkey'; END IF;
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
    RETURN NEW;
END;
$$;
CREATE TRIGGER rule_admission_fence BEFORE INSERT OR UPDATE OF enabled, project_id, dataset_id, evaluator_id
    ON evaluator_rules FOR EACH ROW EXECUTE FUNCTION check_rule_dependencies();

CREATE FUNCTION fence_deleted_rule() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE jobs SET status = 'cancelled', last_error = 'rule_deleted',
        finished_at = clock_timestamp(), updated_at = clock_timestamp()
        WHERE workspace_id = OLD.workspace_id AND rule_id = OLD.id AND status = 'queued';
    RETURN OLD;
END;
$$;
CREATE TRIGGER rule_deletion_fence BEFORE DELETE ON evaluator_rules
    FOR EACH ROW EXECUTE FUNCTION fence_deleted_rule();

CREATE FUNCTION fence_deleted_evaluator() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM evaluator_rules WHERE workspace_id = NEW.workspace_id AND evaluator_id = NEW.id;
    RETURN NULL;
END;
$$;
CREATE TRIGGER evaluator_deletion_fence AFTER UPDATE OF deleted_at ON evaluators
    FOR EACH ROW WHEN (OLD.deleted_at IS NULL AND NEW.deleted_at IS NOT NULL)
    EXECUTE FUNCTION fence_deleted_evaluator();

CREATE FUNCTION check_runner_dependencies() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND (NEW.state <> 'running' OR OLD.state = 'running') THEN RETURN NEW; END IF;
    PERFORM 1 FROM projects WHERE id = NEW.project_id
        AND workspace_id = NEW.workspace_id AND deleted_at IS NULL FOR SHARE;
    IF NOT FOUND THEN RAISE EXCEPTION 'project is deleted' USING ERRCODE = '23503'; END IF;
    PERFORM 1 FROM datasets WHERE id = NEW.dataset_id
        AND workspace_id = NEW.workspace_id AND deleted_at IS NULL FOR SHARE;
    IF NOT FOUND THEN RAISE EXCEPTION 'dataset is deleted' USING ERRCODE = '23503'; END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER runner_admission_fence BEFORE INSERT OR UPDATE OF state ON experiment_runners
    FOR EACH ROW EXECUTE FUNCTION check_runner_dependencies();
