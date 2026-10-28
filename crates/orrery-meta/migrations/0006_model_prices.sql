-- Model prices as ingest uses them (docs/contracts/data-model.md sections 9
-- and 12), shaped like LangSmith's model pricing map:
--
-- - provider is optional: NULL prices the model whatever its provider (a
--   model behind an OpenAI-compatible gateway reports the gateway's client
--   as its provider);
-- - prices may be broken down per token type (input: cache_read,
--   cache_creation, audio, ...; output: reasoning, ...), in USD per million
--   tokens, replacing the single cache-read column;
-- - every row records where it came from: the API (workspace rows), a
--   seed migration, or `orrery admin sync-prices` (OpenRouter's models API).
--
-- Rows are only ever added, never updated or deleted (except with their
-- workspace), so a price applies to events received after its created_at
-- and a replay reproduces the costs of the original ingest.

ALTER TABLE model_prices ALTER COLUMN provider DROP NOT NULL;

ALTER TABLE model_prices
    ADD COLUMN input_price_details jsonb NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN output_price_details jsonb NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN source text NOT NULL DEFAULT 'api';

-- Rows written before this migration: global ones count as seeds, and
-- their cache-read price becomes the cache_read entry of the input
-- breakdown.
UPDATE model_prices SET source = 'seed' WHERE workspace_id IS NULL;
UPDATE model_prices
SET input_price_details = jsonb_build_object('cache_read', cache_read_usd_per_million)
WHERE cache_read_usd_per_million IS NOT NULL;
ALTER TABLE model_prices DROP COLUMN cache_read_usd_per_million;

ALTER TABLE model_prices
    ADD CONSTRAINT model_prices_provider_check
        CHECK (provider IS NULL OR (provider <> '' AND length(provider) <= 128)),
    ADD CONSTRAINT model_prices_model_pattern_length_check
        CHECK (length(model_pattern) <= 512),
    ADD CONSTRAINT model_prices_source_check
        CHECK (source IN ('api', 'seed', 'openrouter')),
    -- Every breakdown is an object of non-negative numbers.
    ADD CONSTRAINT model_prices_price_details_check CHECK (
        jsonb_typeof(input_price_details) = 'object'
        AND jsonb_typeof(output_price_details) = 'object'
        AND NOT jsonb_path_exists(input_price_details, '$.* ? (@.type() != "number" || @ < 0)')
        AND NOT jsonb_path_exists(output_price_details, '$.* ? (@.type() != "number" || @ < 0)')
    ),
    -- A workspace row is created through the API; seeds and imports are
    -- global.
    ADD CONSTRAINT model_prices_source_scope_check
        CHECK ((workspace_id IS NULL) = (source <> 'api'));

-- Lookups happen in memory (each ingest process caches every row); the
-- table is read whole, and listed per workspace newest first.
DROP INDEX model_prices_lookup_idx;
CREATE INDEX model_prices_listing_idx ON model_prices (workspace_id, created_at DESC, id DESC);
