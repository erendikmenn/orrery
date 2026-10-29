-- Contract: data-model sections 11 and 12. Read-only, scoped, no key material.
SELECT json_build_object(
 'datasets', (SELECT coalesce(json_agg(json_build_object('id', id,
   'latest_version', latest_version, 'example_count', example_count)), '[]')
   FROM datasets WHERE workspace_id = $1 AND deleted_at IS NULL),
 'versions', (SELECT coalesce(json_agg(json_build_object('dataset_id', dataset_id,
   'version', version) ORDER BY version), '[]') FROM dataset_versions WHERE workspace_id = $1),
 'revisions', (SELECT coalesce(json_agg(json_build_object('id', example_id,
   'from', version_from, 'to', version_to, 'inputs', inputs, 'outputs', outputs,
   'metadata', metadata, 'splits', splits)), '[]') FROM example_revisions WHERE workspace_id = $1),
 'jobs', (SELECT coalesce(json_agg(json_build_object('id', id, 'status', status,
   'attempts', attempts, 'max_attempts', max_attempts,
   'idempotency_key', idempotency_key, 'locked_by', locked_by,
   'key_present', lease_key_sha256 IS NOT NULL)), '[]') FROM jobs WHERE workspace_id = $1),
 'items', (SELECT coalesce(json_agg(json_build_object('id', id, 'status', status,
   'reserved_by', reserved_by, 'reserved_until', reserved_until)), '[]')
   FROM annotation_queue_items WHERE workspace_id = $1),
 'configs', (SELECT coalesce(json_agg(json_build_object('key', feedback_key,
   'config', config)), '[]') FROM feedback_configs WHERE workspace_id = $1)
)::text AS snapshot
