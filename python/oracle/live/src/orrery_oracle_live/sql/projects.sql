-- Contract: data-model 12. Workspace-scoped metadata observation, no credentials.
SELECT id::text, workspace_id::text, name FROM projects
WHERE workspace_id = $1::uuid ORDER BY id
