-- The names a project had before it was renamed (data-model 8.4 and 12).
--
-- A replay resolves a `session_name` as of the record's receive time. Without
-- history it could only see each project's current name, so a run sent to
-- project P under name N, P renamed and N then taken by a new project P2,
-- replayed into P2. Each rename now records the name it replaced with the
-- time that name was given (`named_at`, NULL when the project had it from its
-- creation) and the time it was taken away (`renamed_at`), and the project
-- keeps the time its current name was given (`name_since`, NULL likewise).
-- Renames before this migration keep no history: those projects read as named
-- since creation.

ALTER TABLE projects ADD COLUMN name_since timestamptz;

CREATE TABLE project_names (
    workspace_id uuid NOT NULL,
    project_id uuid NOT NULL,
    name text NOT NULL,
    named_at timestamptz,
    renamed_at timestamptz NOT NULL,
    FOREIGN KEY (project_id, workspace_id) REFERENCES projects (id, workspace_id)
        ON DELETE CASCADE,
    CHECK (named_at IS NULL OR named_at <= renamed_at)
);

CREATE INDEX project_names_name_idx ON project_names (workspace_id, name);
CREATE INDEX project_names_project_idx ON project_names (project_id, workspace_id);

CREATE FUNCTION record_project_rename() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.name IS DISTINCT FROM NEW.name THEN
        INSERT INTO project_names (workspace_id, project_id, name, named_at, renamed_at)
            VALUES (OLD.workspace_id, OLD.id, OLD.name, OLD.name_since, now());
        NEW.name_since := now();
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER projects_record_rename
    BEFORE UPDATE OF name ON projects
    FOR EACH ROW
    EXECUTE FUNCTION record_project_rename();
