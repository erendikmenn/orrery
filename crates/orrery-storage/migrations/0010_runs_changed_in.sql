-- runs_changed_in: the merged state of the runs of several projects that
-- received an event after `since` (dataset rules scan every experiment of
-- a dataset in one read; docs/adr/0016). The same plan as runs_changed:
-- the raw rows of runs are pruned with idx_last_received to the keys of
-- the runs that changed, and only those runs are merged, through the
-- primary key.
--   SELECT ... FROM runs_changed_in(workspace_id = '...',
--                                   project_ids = ['...', '...'],
--                                   since = '2026-10-27 10:00:00')
CREATE VIEW IF NOT EXISTS runs_changed_in AS
SELECT *
FROM runs_merged(workspace_id = {workspace_id:UUID})
WHERE project_id IN {project_ids:Array(UUID)}
    AND (project_id, start_time, run_id) IN (
        SELECT project_id, start_time, run_id
        FROM runs
        WHERE workspace_id = {workspace_id:UUID}
            AND project_id IN {project_ids:Array(UUID)}
            AND last_received_at > {since:DateTime64(6, 'UTC')}
    );
