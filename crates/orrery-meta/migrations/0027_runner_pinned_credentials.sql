-- F-DEL row 11 (ADR 0030): a running experiment retains the credentials of
-- its pinned evaluator revisions, as it retains its target's (migration
-- 0019). Revisions keep their credential without a foreign key because
-- history must not block its deletion, and a replaced or deleted evaluator
-- releases its live reference, so a running experiment's judges were
-- unfenced. A row here exists exactly while its runner is running, and
-- finished or cancelled experiments retain nothing. Inserting takes the
-- key-share lock that serializes with deleting the credential.
CREATE TABLE experiment_runner_credentials (
    project_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    credential_id uuid NOT NULL,
    PRIMARY KEY (project_id, workspace_id, credential_id),
    FOREIGN KEY (project_id, workspace_id)
        REFERENCES experiment_runners (project_id, workspace_id) ON DELETE CASCADE,
    CONSTRAINT runner_pinned_credential_in_use FOREIGN KEY (credential_id, workspace_id)
        REFERENCES provider_credentials (id, workspace_id)
);

-- A credential's blockers.
CREATE INDEX experiment_runner_credentials_credential_idx
    ON experiment_runner_credentials (workspace_id, credential_id);

CREATE FUNCTION sync_runner_credentials() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.state = 'running' AND (TG_OP = 'INSERT' OR OLD.state <> 'running') THEN
        INSERT INTO experiment_runner_credentials (project_id, workspace_id, credential_id)
        SELECT DISTINCT NEW.project_id, NEW.workspace_id, rev.provider_credential_id
            FROM jsonb_to_recordset(NEW.evaluators) AS pinned (evaluator_id uuid, revision integer)
            JOIN evaluator_revisions rev ON rev.evaluator_id = pinned.evaluator_id
                AND rev.revision = pinned.revision AND rev.workspace_id = NEW.workspace_id
            WHERE rev.provider_credential_id IS NOT NULL;
    ELSIF TG_OP = 'UPDATE' AND NEW.state <> 'running' AND OLD.state = 'running' THEN
        DELETE FROM experiment_runner_credentials
            WHERE project_id = NEW.project_id AND workspace_id = NEW.workspace_id;
    END IF;
    RETURN NULL;
END;
$$;
CREATE TRIGGER runner_credential_pins AFTER INSERT OR UPDATE OF state ON experiment_runners
    FOR EACH ROW EXECUTE FUNCTION sync_runner_credentials();

-- Running experiments of older binaries; a credential already gone cannot
-- be retained.
INSERT INTO experiment_runner_credentials (project_id, workspace_id, credential_id)
SELECT DISTINCT r.project_id, r.workspace_id, rev.provider_credential_id
    FROM experiment_runners r
    CROSS JOIN LATERAL jsonb_to_recordset(r.evaluators) AS pinned (evaluator_id uuid, revision integer)
    JOIN evaluator_revisions rev ON rev.evaluator_id = pinned.evaluator_id
        AND rev.revision = pinned.revision AND rev.workspace_id = r.workspace_id
    JOIN provider_credentials c ON c.id = rev.provider_credential_id
        AND c.workspace_id = r.workspace_id
    WHERE r.state = 'running';
