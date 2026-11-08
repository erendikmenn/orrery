-- Workspace redaction policies (ADR 0034): each change is a new revision,
-- kept with who made it. The current policy is the highest revision; a
-- workspace without a row uses the default identity attribute set.
-- Every process caches a policy for 10 s; the trigger tells every other
-- process at once, on the 'orrery_cache' channel
-- ('redaction_policy:<workspace id>').
CREATE TABLE workspace_redaction_policies (
    workspace_id uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    revision bigint NOT NULL,
    keep_keys text[] NOT NULL DEFAULT '{}',
    drop_keys text[] NOT NULL DEFAULT '{}',
    changed_by text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (workspace_id, revision)
);

CREATE FUNCTION notify_redaction_policy_cache() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_notify('orrery_cache', 'redaction_policy:' || NEW.workspace_id);
    RETURN NULL;
END;
$$;

CREATE TRIGGER workspace_redaction_policies_cache_notify
    AFTER INSERT ON workspace_redaction_policies
    FOR EACH ROW
    EXECUTE FUNCTION notify_redaction_policy_cache();
