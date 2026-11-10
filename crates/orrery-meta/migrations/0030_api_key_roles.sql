-- API key roles (ADR 0034). An `admin` key may run destructive operations
-- (trace deletion, redaction policy changes) and create or revoke admin
-- keys; a `member` key keeps every other power. Existing keys, and keys a
-- binary of the previous schema inserts, become members.
ALTER TABLE api_keys
    ADD COLUMN role text NOT NULL DEFAULT 'member'
        CHECK (role IN ('member', 'admin'));
