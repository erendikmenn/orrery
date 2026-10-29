-- Rate limits of BYOK provider credentials (docs/architecture.md section
-- 9): calls per minute, and tokens per minute and model. A job that calls
-- a credential's model draws from token buckets with these capacities
-- (rate_limit_buckets, created by the queue from the latest limits); NULL
-- means no limit.
ALTER TABLE provider_credentials
    ADD COLUMN requests_per_minute integer CHECK (requests_per_minute > 0),
    ADD COLUMN tokens_per_minute integer CHECK (tokens_per_minute > 0);

-- A credential's base URL is at most 2 KiB (it is sent with every call).
ALTER TABLE provider_credentials
    ADD CONSTRAINT provider_credentials_base_url_length CHECK (octet_length(base_url) <= 2048);
