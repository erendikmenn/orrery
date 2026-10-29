-- Contract: data-model 5.6. Product view is compared to the independent merge.
SELECT * FROM orrery.runs_merged(workspace_id = {workspace:UUID})
WHERE trace_id = {trace:UUID} ORDER BY run_id
