-- Contract: data-model sections 8.4 and 10. Raw rows retain tombstones; the oracle selects versions.
SELECT id, workspace_id, project_id, run_id, trace_id, run_start_time, thread_id, key, score,
       score_is_bool, value, correction, comment, source_type, source_user_id, source_user_name,
       source_metadata, source_run_id, comparative_experiment_id, feedback_group_id,
       feedback_config, extra, is_error, created_at, modified_at, version, is_deleted
FROM orrery.feedback_v2
WHERE workspace_id = {workspace:UUID}
ORDER BY id, version
