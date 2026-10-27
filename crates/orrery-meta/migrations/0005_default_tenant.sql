-- The default organization and the default workspace of each organization.
--
-- Local mode (ORRERY_AUTH=local) acts in the instance's default
-- organization, and a request that names no workspace acts in that
-- organization's default workspace (docs/architecture.md section 7). The
-- first organization ever created is the default one, and the first
-- workspace of an organization is its default workspace, however they are
-- created (local-mode bootstrap, ORRERY_BOOTSTRAP_API_KEY, the admin
-- commands, the API). The triggers below set the flag when the row is
-- inserted and serialize concurrent first inserts, so two processes
-- bootstrapping at once cannot both create a default; the partial unique
-- indexes guarantee at most one default of each.

ALTER TABLE organizations ADD COLUMN is_default boolean NOT NULL DEFAULT false;
CREATE UNIQUE INDEX organizations_default_idx ON organizations ((true)) WHERE is_default;

ALTER TABLE workspaces ADD COLUMN is_default boolean NOT NULL DEFAULT false;
CREATE UNIQUE INDEX workspaces_default_idx ON workspaces (organization_id) WHERE is_default;

-- Rows created before this migration: the oldest organization, and the
-- oldest workspace of every organization.
UPDATE organizations SET is_default = true
WHERE id = (SELECT id FROM organizations ORDER BY created_at, id LIMIT 1);

UPDATE workspaces SET is_default = true
WHERE id IN (
    SELECT DISTINCT ON (organization_id) id FROM workspaces
    ORDER BY organization_id, created_at, id
);

-- A transaction-scoped advisory lock (a fixed key of orrery's own) makes
-- concurrent organization inserts take turns, and each statement of a
-- volatile function sees the rows committed before it ran, so only the
-- first insert finds no default.
CREATE FUNCTION set_default_organization() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(7239817264001);
    NEW.is_default := NOT EXISTS (SELECT 1 FROM organizations WHERE is_default);
    RETURN NEW;
END;
$$;

CREATE TRIGGER organizations_default
    BEFORE INSERT ON organizations
    FOR EACH ROW EXECUTE FUNCTION set_default_organization();

-- Workspace inserts of one organization take turns on the organization's
-- row (FOR NO KEY UPDATE does not conflict with the foreign-key checks).
CREATE FUNCTION set_default_workspace() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM 1 FROM organizations WHERE id = NEW.organization_id FOR NO KEY UPDATE;
    NEW.is_default := NOT EXISTS (
        SELECT 1 FROM workspaces WHERE organization_id = NEW.organization_id AND is_default
    );
    RETURN NEW;
END;
$$;

CREATE TRIGGER workspaces_default
    BEFORE INSERT ON workspaces
    FOR EACH ROW EXECUTE FUNCTION set_default_workspace();
