-- Contract: data-model 4.1, 5.6, 8; campaign IO 4.2 schema fingerprint.
SELECT table, name, type, position FROM system.columns
WHERE database = 'orrery' AND table IN
('run_events', 'runs', 'feedback_v2', 'run_attachments', 'trace_runs', 'runs_merged')
ORDER BY table, position
