-- Contract: data-model 5.6. Product view is an observed value, never the expected model.
SELECT * FROM orrery.trace_runs(workspace_id = {workspace:UUID}, trace_id = {trace:UUID})
ORDER BY run_id
