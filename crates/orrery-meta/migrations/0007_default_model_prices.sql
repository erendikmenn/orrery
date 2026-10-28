-- Built-in default prices of common models (docs/contracts/data-model.md
-- section 9), so costs are computed out of the box.
--
-- Source: the vendors' published prices as listed by OpenRouter's public
-- models API (https://openrouter.ai/api/v1/models), read on 2026-10-28:
-- `pricing.prompt` and `pricing.completion` (USD per token, here per
-- million), `input_cache_read` as the `cache_read` price and
-- `input_cache_write` as the `cache_creation` price of the input
-- breakdown. Google's cache-write figure is a prorated storage charge, not a
-- per-token price, and is left out. Models with a higher price above a
-- prompt size (OpenRouter's `overrides`) get their base tier: orrery does
-- not model tiers. Prices are facts, reviewed by hand; no third-party price
-- table is copied.
--
-- Each row is global (workspace_id NULL) and prices every provider
-- (provider NULL): a model behind an OpenAI-compatible gateway such as
-- OpenRouter reports the client's provider (`openai`). The patterns match
-- the vendor's model name, with or without OpenRouter's vendor prefix and
-- a date suffix (`claude-haiku-5-5`, `claude-haiku-5-5-20261007`,
-- `anthropic/claude-haiku-5.5`).
--
-- These rows go stale: newer prices are new rows (a later migration, or
-- `orrery admin sync-prices`, whose rows win ties by being newer), and a
-- workspace's own rows win over every global row.

INSERT INTO model_prices
    (workspace_id, provider, model_pattern, input_usd_per_million,
     output_usd_per_million, input_price_details, output_price_details, source)
SELECT NULL, NULL, pattern, input, output, input_details::jsonb, '{}'::jsonb, 'seed'
FROM (VALUES
    -- Anthropic
    ('^(?:anthropic/)?claude-(?:haiku-5[.-]5|5[.-]5-haiku)(?:-\d{8})?$', 0.1, 0.5,
     '{"cache_read": 0.01, "cache_creation": 0.125}'),
    ('^(?:anthropic/)?claude-(?:sonnet-5[.-]5|5[.-]5-sonnet)(?:-\d{8})?$', 2, 10,
     '{"cache_read": 0.1, "cache_creation": 2.5}'),
    ('^(?:anthropic/)?claude-(?:opus-5[.-]5|5[.-]5-opus)(?:-\d{8})?$', 4, 20,
     '{"cache_read": 0.2, "cache_creation": 5}'),
    ('^(?:anthropic/)?claude-(?:opus-4[.-]8|4[.-]8-opus)(?:-\d{8})?$', 5, 25,
     '{"cache_read": 0.5, "cache_creation": 6.25}'),
    ('^(?:anthropic/)?claude-(?:sonnet-4[.-]6|4[.-]6-sonnet)(?:-\d{8})?$', 3, 15,
     '{"cache_read": 0.3, "cache_creation": 3.75}'),
    ('^(?:anthropic/)?claude-(?:haiku-4[.-]5|4[.-]5-haiku)(?:-\d{8})?$', 1, 5,
     '{"cache_read": 0.1, "cache_creation": 1.25}'),
    -- OpenAI
    ('^(?:openai/)?gpt-6\.1-terra(?:-\d{4}-\d{2}-\d{2}|-\d{8})?$', 1, 5,
     '{"cache_read": 0.05, "cache_creation": 1.25}'),
    ('^(?:openai/)?gpt-6\.1-sol(?:-\d{4}-\d{2}-\d{2}|-\d{8})?$', 2, 10,
     '{"cache_read": 0.1, "cache_creation": 2.5}'),
    ('^(?:openai/)?gpt-6-luna(?:-\d{4}-\d{2}-\d{2}|-\d{8})?$', 0.1, 0.5,
     '{"cache_read": 0.01, "cache_creation": 0.125}'),
    ('^(?:openai/)?gpt-6-astra(?:-\d{4}-\d{2}-\d{2}|-\d{8})?$', 10, 50,
     '{"cache_read": 1, "cache_creation": 12.5}'),
    ('^(?:openai/)?gpt-5\.4-mini(?:-\d{4}-\d{2}-\d{2}|-\d{8})?$', 0.75, 4.5,
     '{"cache_read": 0.075}'),
    ('^(?:openai/)?gpt-5\.4-nano(?:-\d{4}-\d{2}-\d{2}|-\d{8})?$', 0.2, 1.25,
     '{"cache_read": 0.02}'),
    -- Google
    ('^(?:google/|models/)?gemini-4-argon(?:-\d{8})?$', 2, 10,
     '{"cache_read": 0.1}'),
    ('^(?:google/|models/)?gemini-3\.8-flash(?:-\d{8})?$', 0.825, 4.125,
     '{"cache_read": 0.0825}'),
    ('^(?:google/|models/)?gemini-3\.5-flash-lite(?:-\d{8})?$', 0.3, 2.5,
     '{"cache_read": 0.03}')
) AS seed (pattern, input, output, input_details);
