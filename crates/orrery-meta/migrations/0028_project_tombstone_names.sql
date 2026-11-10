-- LC 4.7: a late `patch` naming a project checks whether that name lost a
-- project after the run started (ADR 0035). Reads by name reach live projects
-- through projects_name_idx; this index does the same for tombstones.
CREATE INDEX projects_tombstone_name_idx ON projects (workspace_id, name, deleted_at)
    WHERE deleted_at IS NOT NULL;
