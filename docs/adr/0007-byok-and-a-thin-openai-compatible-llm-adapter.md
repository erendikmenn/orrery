# 0007. BYOK credentials and a thin OpenAI-compatible LLM adapter

- **Status:** Accepted; amended by [0013](0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md)
  (LLM calls go through an orrery-side proxy; the key never reaches the worker)
- **Date:** 2026-10-27

## Context

LLM-as-judge evaluators and orrery's experiment runner call LLMs with the
customer's own provider keys (bring your own key, BYOK). Those keys must be
stored encrypted at rest, decrypted only where needed, and never leak into
logs, traces, archives or API responses. In AWS the platform will later use
KMS; locally there is no KMS.

Most providers and gateways, including OpenRouter (the provider used for
orrery's own tests), OpenAI and customer-run gateways (LiteLLM proxy, Portkey,
Bifrost), speak the OpenAI-compatible chat completions API.

The ecosystem's default provider abstraction is LiteLLM, but it had two
supply-chain compromises in 2026:

- 24 March: `litellm` 1.82.7 and 1.82.8 on PyPI carried a credential stealer
  for about 40 minutes.
- 21 October: `litellm` 1.107.0 on PyPI (about 2 hours) and several Docker
  tags including `latest` and `main-stable` (about 2.5 hours) carried
  credential-stealing malware that ran from Python startup hooks, so merely
  starting Python in an affected environment could be enough.

LiteLLM's Python proxy is also the slowest and most memory-hungry gateway in
every 2026 benchmark reviewed (vendor benchmarks; the differences hardly matter
next to real model latency, but memory per replica does). An evaluation worker
holds many tenants' keys, which makes it an attractive target.

## Decision

**LLM access: a thin, in-house adapter.**

- `orrery-worker` defines an `LLMProvider` interface and implements it once
  for the OpenAI-compatible chat completions API, directly over `httpx`:
  chat messages, structured output (`response_format` with a JSON schema where
  the provider supports it), token usage and cost extraction (including
  provider-reported cost when present), timeouts, and surfacing `Retry-After`
  to the job queue ([ADR 0004](0004-postgres-for-metadata-and-the-job-queue.md)).
- A provider credential is a base URL, an API key, a default model and
  optional extra headers. OpenRouter, OpenAI and any customer gateway work
  through the same "custom endpoint" shape; orrery bundles no gateway.
- **No LiteLLM**, as a library or as a proxy, anywhere in orrery's
  dependencies or deployment. Python dependencies are locked with hashes in
  `uv.lock`, and new dependencies follow the license and review rules of
  [ADR 0009](0009-dependency-license-policy-and-private-first-repo.md).

**BYOK at rest: AES-256-GCM envelope encryption.**

- A 256-bit master key from `ORRERY_MASTER_KEY` (with a key id for rotation)
  wraps a random 256-bit data key per workspace; the wrapped data key is stored
  in Postgres.
- Each credential secret is encrypted with its workspace's data key using
  AES-256-GCM with a random 96-bit nonce and associated data binding the
  ciphertext to its workspace and credential id.
- Encryption uses the RustCrypto `aes-gcm` crate; plaintext lives in zeroized
  buffers.
- Decryption happens only in the `api` role: for a worker that currently holds
  the lease of a job referencing the credential, or for an explicit connection
  test. Secrets are never returned by read endpoints, logged, archived or
  traced.
- The wrapping step is behind a `KeyWrapper` trait. A later AWS KMS
  implementation wraps data keys under a shared CMK with the workspace id as
  encryption context; per-workspace or customer-managed CMKs can be offered as
  a premium option. Deleting a workspace's wrapped data key crypto-shreds all
  its credentials.

## Consequences

- The LLM dependency surface is one well-known HTTP client, and orrery
  controls retries, usage accounting and tracing of evaluator calls.
- Customers who need LiteLLM, Portkey or Bifrost features can still run their
  own gateway and point a credential at it.
- orrery maintains the adapter and absorbs provider quirks; structured-output
  support varies by model, so the adapter validates results against the schema
  and reports invalid output as an evaluator error.
- Providers without an OpenAI-compatible endpoint (for example native Anthropic
  or Bedrock APIs) need a gateway for now. Bedrock with cross-account IAM roles
  and external ids is a later addition.
- A master key in an environment variable is weaker than KMS: anyone who can
  read the process environment can decrypt all credentials. This is acceptable
  for local and private deployments; hosted SaaS uses KMS.
- While a worker runs a job, the plaintext key is in the Python worker's
  memory. An orrery-side LLM proxy that keeps keys inside the Rust process is
  an open question in the architecture document.

## Alternatives considered

- **LiteLLM** (SDK or proxy). Rejected: two supply-chain compromises in 2026
  that targeted exactly the credentials orrery would hold, plus the heaviest
  runtime footprint among gateways.
- **any-llm** (Mozilla.ai, Apache-2.0; the research report's suggestion for
  Python). Rejected for v1: it pulls in each provider's official SDK, a much
  larger dependency surface than an OpenAI-compatible endpoint requires.
  Reconsider if native provider features become necessary.
- **The official `openai` Python SDK as the client.** Rejected for v1: a
  larger dependency with its own retry behavior, while the queue needs to own
  retries and `Retry-After` handling. A plain HTTP client is enough for one
  endpoint shape.
- **AWS Secrets Manager (one secret per tenant).** Rejected: AWS-only, so no
  local mode, and about $0.40 per secret per month versus envelope encryption
  with one key.
- **HashiCorp Vault or OpenBao.** Rejected: an extra always-on service for
  every installation. Vault's license (BSL) is also not allowed ([ADR 0009](0009-dependency-license-policy-and-private-first-repo.md));
  the OpenBao fork (MPL-2.0) would be allowed but has the same operational
  cost.
- **One data key per credential instead of per workspace.** Rejected: a
  per-workspace data key gives per-tenant crypto-shredding with fewer KMS
  calls later; per-credential keys add no meaningful isolation inside one
  workspace.
- **Storing credentials in plaintext, or reversibly encoded.** Rejected
  outright.
