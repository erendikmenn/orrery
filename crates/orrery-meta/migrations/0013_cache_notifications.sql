-- Cross-process cache invalidation (docs/architecture.md section 4).
--
-- Every process caches project lookups (ingest, 60 s) and the records of
-- API keys and worker tokens (authentication, 10 s). The process that
-- changes one forgets it at once; these triggers tell every other
-- process too, on the 'orrery_cache' channel, so a project renamed or
-- deleted, or a key or token revoked, through one process stops being
-- used by all of them within milliseconds instead of a cache lifetime.
-- Notifications are not durable: a listener that reconnects forgets
-- everything it cached, and the lifetimes stay as the bound.
--
-- Payloads: 'project:<workspace id>:<project id>', 'api_key:<prefix>',
-- 'worker_token:<prefix>' (prefixes are not secret).

CREATE FUNCTION notify_project_cache() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE'
        AND OLD.name IS NOT DISTINCT FROM NEW.name
        AND OLD.deleted_at IS NOT DISTINCT FROM NEW.deleted_at THEN
        RETURN NULL;
    END IF;
    PERFORM pg_notify('orrery_cache', 'project:' || OLD.workspace_id || ':' || OLD.id);
    RETURN NULL;
END;
$$;

CREATE TRIGGER projects_cache_notify
    AFTER UPDATE OF name, deleted_at OR DELETE ON projects
    FOR EACH ROW
    EXECUTE FUNCTION notify_project_cache();

CREATE FUNCTION notify_api_key_cache() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE'
        AND OLD.revoked_at IS NOT DISTINCT FROM NEW.revoked_at
        AND OLD.expires_at IS NOT DISTINCT FROM NEW.expires_at THEN
        RETURN NULL;
    END IF;
    PERFORM pg_notify('orrery_cache', 'api_key:' || OLD.prefix);
    RETURN NULL;
END;
$$;

CREATE TRIGGER api_keys_cache_notify
    AFTER UPDATE OF revoked_at, expires_at OR DELETE ON api_keys
    FOR EACH ROW
    EXECUTE FUNCTION notify_api_key_cache();

CREATE FUNCTION notify_worker_token_cache() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND OLD.revoked_at IS NOT DISTINCT FROM NEW.revoked_at THEN
        RETURN NULL;
    END IF;
    PERFORM pg_notify('orrery_cache', 'worker_token:' || OLD.prefix);
    RETURN NULL;
END;
$$;

CREATE TRIGGER worker_tokens_cache_notify
    AFTER UPDATE OF revoked_at OR DELETE ON worker_tokens
    FOR EACH ROW
    EXECUTE FUNCTION notify_worker_token_cache();
