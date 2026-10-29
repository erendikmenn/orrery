# 0008. Testing with real containers, real SDKs and OpenRouter

- **Status:** Accepted
- **Date:** 2026-10-27

## Context

orrery's riskiest code sits at integration boundaries:

- ClickHouse behavior that only a real server shows: materialized views,
  aggregate states and merge-on-read ([ADR 0003](0003-clickhouse-with-an-event-model.md)), the text index, background
  merges.
- Postgres concurrency: `FOR UPDATE SKIP LOCKED` leases, fairness and token
  buckets under parallel workers ([ADR 0004](0004-postgres-for-metadata-and-the-job-queue.md)).
- Wire formats defined by third-party SDK source rather than a specification:
  LangSmith multipart with zstd, 409 handling, `/info` flags, OTLP over HTTP and
  gRPC ([ADR 0005](0005-langsmith-sdk-compatibility-and-otlp-ingest.md)).
- LLM providers: structured-output support, usage reporting, rate limiting
  ([ADR 0007](0007-byok-and-a-thin-openai-compatible-llm-adapter.md)).

Mocks or fakes of these systems would encode our own assumptions about them,
which is exactly what needs testing. Much of orrery's code is written by AI
agents, which makes ground-truth tests against real systems more important,
not less. On the other hand, real LLM calls cost money and can flake, and
contributors (and forks in CI) may not have an API key.

## Decision

Tests are layered, and each layer uses real dependencies:

- **Unit tests** (no I/O) next to the code: Rust `cargo test`, Python pytest,
  UI vitest. They cover parsers, normalization rules, the merge semantics
  (with property tests that permute, duplicate and replay events), the filter
  AST, the crypto envelope and the queue state machine. Parser tests use
  fixtures captured from real SDK traffic, scrubbed of secrets.
- **Integration tests** run against real ClickHouse and Postgres containers
  from `deploy/docker-compose.yml`, never against mocks of those databases.
  Rust integration tests are marked
  `#[ignore = "needs containers: just test-integration"]`, read
  `ORRERY_CLICKHOUSE_URL` / `ORRERY_DATABASE_URL` (defaults from
  `deploy/.env.example`) and isolate themselves with fresh workspace ids, or
  fresh databases where schemas change. They include conformance suites for
  the storage, blob and queue interfaces, tenant-isolation tests, and an
  archive replay test that rebuilds the store and compares query results.
- **End-to-end tests** (`scripts/e2e.sh`, `just e2e`) build and start
  `orrery --role all`, then run `pytest -m e2e` with the **real** `langsmith`
  SDK (tracing, multipart with zstd, feedback, datasets, `evaluate()` with an
  orrery-side LLM judge) and the **real** OpenTelemetry SDK (OTLP over HTTP and
  gRPC, GenAI instrumentation). SDK versions are pinned in `python/uv.lock`;
  these tests are the compatibility contract.
- **Real LLM calls use an ordered provider chain** (amended 2026-10-29,
  campaign decision D16): OpenAI (`OPENAI_API_KEY`,
  `https://api.openai.com/v1`, `gpt-4.1-nano`), then Anthropic
  (`ANTHROPIC_API_KEY`, `https://api.anthropic.com/v1/`, `claude-haiku-5-5`),
  then OpenRouter (`OPENROUTER_API_KEY`, `https://openrouter.ai/api/v1`,
  `anthropic/claude-haiku-5.5`). Missing keys are unavailable candidates.
  - Python and JS must share the selection policy and report the provider
    serving each run. Only explicit exhausted quota, credit or billing
    failures permit advancing; HTTP status alone does not prove exhaustion.
    Transient 429/5xx retry on the same provider with bounded backoff; retry
    exhaustion fails the test. Authentication, invalid models and malformed
    requests fail visibly rather than silently selecting another provider.
  - `ORRERY_TEST_LLM_PROVIDER` pins selection to one provider;
    `ORRERY_TEST_MODEL` overrides its default model. Invalid pins fail.
    Skip cleanly only when every eligible provider is missing or exhausted.
  - Token use stays tiny: short prompts, small `max_tokens`, bounded agent
    steps, and per-run caps computed from provider-reported usage.
  - Keys are read from the environment only at transport boundaries, never
    printed, logged, written to files/snapshots or exposed in traceback
    locals. BYOK credentials travel only through orrery's API and are
    stored encrypted.
  - LLM assertions are structural (successful call, schema, usage, feedback
    in range), never exact generated text or a provider-specific model alias.
- **CI** mirrors the local recipes: `check` (lint, unit tests, build),
  `integration` (containers) and `e2e` (containers, orrery, SDKs, with provider
  keys from CI secrets; LLM tests skip where no provider is usable, such as pull requests from forks).
- Containers started for verification are stopped afterwards (`just dev-down`);
  CI tears them down with `docker compose ... down -v`.
- Playwright UI tests come later.

## Consequences

- Bugs in our understanding of ClickHouse, Postgres, the SDKs and providers
  surface in tests instead of in production.
- Compatibility with the LangSmith SDK is defined by executable tests, so SDK
  upgrades are safe to evaluate.
- Running integration and end-to-end tests needs Docker and takes longer than
  unit tests; `just check` stays container-free for fast iteration.
- LLM-backed tests cost a little money per run and can fail when a provider or
  model is down; structural assertions, minimal calls and the model override
  keep this manageable.
- Model availability changes over time; the default model id may need updating.
- Shared containers require disciplined test isolation (unique workspaces,
  no global state).

## Alternatives considered

- **Mocks or in-memory fakes of ClickHouse and Postgres.** Rejected: they
  cannot reproduce merges, aggregate functions, the text index or lock
  semantics, and would test our assumptions instead of the systems.
- **Testcontainers per test or per suite.** Not chosen for now: one shared
  compose stack is faster, matches local development exactly and is simple in
  CI. Can be revisited if isolation problems appear.
- **Recorded HTTP interactions (VCR-style) instead of live LLM calls.**
  Rejected as the main strategy: recordings freeze provider behavior and hide
  changes in structured-output support or usage reporting. Captured SDK
  requests are still used as parser fixtures in unit tests.
- **A local model (for example via Ollama) for tests.** Rejected: heavy to set
  up, slow, and different from the hosted providers users connect.
- **Skipping end-to-end tests and relying on documentation of the LangSmith
  API.** Rejected: the SDK's behavior (multipart parts, fallbacks, 409
  handling, `/info` flags) is defined by its source, not by stable public
  documentation.
