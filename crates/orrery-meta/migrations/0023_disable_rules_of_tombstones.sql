-- The fences of 0020 are triggers: dependencies tombstoned before that
-- migration left their rules enabled, and each scan of such a rule fails on
-- job_live_dependency forever. Applies the fence's effects to those rows.
UPDATE jobs j SET status = 'cancelled',
    last_error = CASE WHEN p.deleted_at IS NOT NULL THEN 'project_deleted' ELSE 'dataset_deleted' END,
    finished_at = clock_timestamp(), updated_at = clock_timestamp()
    FROM evaluator_rules r
    LEFT JOIN projects p ON p.id = r.project_id AND p.workspace_id = r.workspace_id
    LEFT JOIN datasets d ON d.id = r.dataset_id AND d.workspace_id = r.workspace_id
    WHERE j.workspace_id = r.workspace_id AND j.rule_id = r.id AND j.status = 'queued'
      AND (p.deleted_at IS NOT NULL OR d.deleted_at IS NOT NULL);

UPDATE evaluator_rules r SET enabled = false, updated_at = clock_timestamp()
    WHERE r.enabled AND (
        EXISTS (SELECT 1 FROM projects p WHERE p.id = r.project_id
            AND p.workspace_id = r.workspace_id AND p.deleted_at IS NOT NULL)
        OR EXISTS (SELECT 1 FROM datasets d WHERE d.id = r.dataset_id
            AND d.workspace_id = r.workspace_id AND d.deleted_at IS NOT NULL));
