-- Worker tokens (docs/adr/0014-worker-tokens-and-lease-bound-job-keys.md):
-- the credentials of eval worker fleets for the worker API
-- (/api/v1/worker/jobs/...), which accepts nothing else and is the only
-- API that accepts them. Like API keys, only the public prefix ("orrw_"
-- and 12 base32 characters) and the SHA-256 of the 32-byte secret are
-- stored; the token is shown once, by `orrery admin create-worker-token`.
-- A token belongs to no workspace: a worker serves every workspace, one
-- leased job (and its job key) at a time.
CREATE TABLE worker_tokens (
    id uuid PRIMARY KEY DEFAULT uuidv7(),
    name text NOT NULL CHECK (name <> ''),
    prefix text NOT NULL UNIQUE CHECK (prefix ~ '^orrw_[a-z2-7]{12}$'),
    secret_sha256 bytea NOT NULL CHECK (octet_length(secret_sha256) = 32),
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz,
    revoked_at timestamptz
);
