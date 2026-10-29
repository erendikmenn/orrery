-- Contract: data-model 3.2, 8.4; campaign C3/C4/T2. Detect unexpected scope/trace rows.
SELECT event_id, workspace_id, seq FROM orrery.run_events
WHERE request_id = {request:UUID} ORDER BY event_id
