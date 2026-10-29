-- Contract: data-model 3.1, 4.1, 5.1-5.3; campaign C3/C4. No inferred expected values.
SELECT * FROM orrery.run_events
WHERE workspace_id = {workspace:UUID} AND trace_id = {trace:UUID}
ORDER BY seq, event_id
