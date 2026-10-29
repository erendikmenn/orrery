# 0013. An orrery-side LLM proxy keeps provider keys in Rust

- **Status:** Accepted
- **Date:** 2026-10-29
- **Amends:** [0007](0007-byok-and-a-thin-openai-compatible-llm-adapter.md)
  (where the plaintext key is used; storage at rest is unchanged)

## Context

[ADR 0007](0007-byok-and-a-thin-openai-compatible-llm-adapter.md) stores
BYOK provider credentials encrypted at rest and left one question open
(architecture section 8): does the Python worker receive a leased job's
decrypted provider key for the duration of the job, or does every LLM
call go through orrery so the key never leaves the Rust process?

Handing the key to the worker means:

- the plaintext key of every tenant whose jobs a worker runs passes through
  the worker's memory, its HTTP client, its exception messages and any
  third-party code it imports, which is exactly the attack surface of the
  2026 LiteLLM compromises ADR 0007 describes;
- code evaluators run user code next to that worker (in a subprocess, but
  on the same host and, without network isolation, with the same network
  access), so a key in the worker is one bug away from a code evaluator;
- every worker needs outbound network access to every provider, and each
  worker must enforce timeouts, response limits and the rate-limit
  accounting the queue relies on.

Routing the calls through orrery keeps the key in the process that
decrypts it, gives one place to enforce egress policy, and lets the queue
see actual token usage per call instead of trusting a worker's report.

## Decision

- **The `api` role serves an OpenAI-compatible chat-completions proxy**
  for leased jobs: `POST /api/v1/worker/llm/chat/completions`, authorized
  by the job's key (`Authorization: Bearer orrj_...`, the API key an
  OpenAI-compatible client sends). The worker's thin adapter
  ([ADR 0007](0007-byok-and-a-thin-openai-compatible-llm-adapter.md), no
  LiteLLM) uses `<orrery>/api/v1/worker/llm` as its base URL. The job
  names the credential and the model it may use (its grants); a request
  for another model is refused. `GET /worker/jobs/{job_id}/credential` is
  dropped from the contract: no endpoint returns a provider secret.
- **Decryption stays in Rust.** The proxy decrypts the credential for the
  call (AES-256-GCM, RustCrypto `aes-gcm` with key schedules zeroized),
  holds the plaintext in zeroized buffers only while the request is sent,
  and adds it as the provider's `Authorization` header. Its header storage
  retains a zeroizing owner through `Bytes` and `HeaderValue`, including
  validation failures and connection failures. Hyper's HTTP serialization
  and rustls/OS transport buffers may make additional copies; their APIs do
  not expose those buffers for application-controlled zeroization. This
  guarantee covers the secret and owned header, not every transport copy.
  Prompts,
  completions and keys are never logged, archived, stored or traced;
  error messages and metrics carry only categories and status codes.
- **Egress policy.** A credential's base URL must be `https://`, without
  user info, query or fragment. Before connecting, the host is resolved
  and every resolved address checked: loopback, private (RFC 1918,
  unique local), link-local, carrier-grade NAT, documentation, multicast,
  unspecified and reserved addresses, cloud metadata addresses, and IPv6
  forms that embed such an IPv4 address are refused, unless the host is
  on the operator allowlist `ORRERY_LLM_ALLOWED_HOSTS`. The connection
  goes to the address that was checked (no second resolution, so DNS
  rebinding cannot swap it), TLS verifies the host name, and redirects
  are never followed. `http://` is accepted only in local mode and only
  for an allowlisted host (a gateway on the developer's machine).
  Native IPv6 is limited to `2000::/3`, minus special-purpose exclusions,
  following the [IANA address-space registry](https://www.iana.org/assignments/ipv6-address-space).
  Mapped, translated, 6to4 and well-known NAT64 addresses inherit the
  embedded IPv4 destination's restrictions. Deprecated IPv4-compatible
  `::/96` addresses remain denied, including compatible public IPv4 addresses.
- **Bounded calls.** Connect and total timeouts
  (`ORRERY_LLM_CONNECT_TIMEOUT_MS`, `ORRERY_LLM_TIMEOUT_MS`), a request
  body limit and a response size cap (`ORRERY_LLM_MAX_RESPONSE_BYTES`);
  the connect deadline covers trust loading, DNS, TCP and the entire TLS
  handshake. Streaming (`stream: true`) is refused in v1, so every response is one
  bounded JSON document whose usage the proxy can read.
- **Rate limits and usage.** A lease reserves one request and the job's
  estimated tokens in its credential's buckets
  ([architecture section 9](../architecture.md#9-job-queue-rate-limiting-and-fairness));
  the first proxied call of the lease uses that reservation, later calls
  reserve again (or are answered 429 with `Retry-After` until the bucket
  refills). After each call the token bucket is corrected by the
  difference between the reservation and the provider's reported usage,
  and the usage is added to the job's totals. A reservation no call used
  is returned when the lease ends.
- **Retryable provider errors.** A provider 429 is answered 429 with the
  provider's `Retry-After` (or a default); provider 5xx, connection
  failures and timeouts are answered 502 or 504. The worker reports them
  as retryable failures, and the queue reschedules with backoff, honoring
  `Retry-After`. Other provider 4xx answers (a revoked key, an unknown
  model, an invalid request) are answered 422 with the provider's status
  in the error details, never its body, and the worker fails the job
  without retrying; so is a base URL the egress policy refuses.
- **Connection tests** (`POST /provider-credentials/{id}/test`) use the
  same egress path, so a credential that cannot be reached safely cannot
  be tested either.

## Consequences

- No plaintext provider key ever reaches Python, a worker host's
  environment or a code evaluator's machine. Workers need no outbound
  network access to providers, only to orrery.
- Egress control, timeouts, response caps and rate-limit accounting live
  in one audited place, tested once (SSRF denial including DNS answers,
  redirects, caps, timeouts, `Retry-After`, secrecy of the key in logs,
  errors, metrics and the archive).
- Every LLM call takes one extra HTTP hop through an `api` process and
  holds a connection there for the call's duration; next to model latency
  the hop is negligible, and `api` processes are stateless and scale out.
- Streaming responses and non-chat endpoints (embeddings) need explicit
  additions to the proxy. Providers that need request signing (Bedrock
  SigV4) need a gateway or a provider-specific proxy path later.
- The `api` role becomes the process that needs egress to LLM providers,
  which is easier to firewall than a fleet of workers.

## Alternatives considered

- **Hand the decrypted key to the worker per lease** (the original
  `GET /worker/jobs/{job_id}/credential`). Rejected: the key lives in
  Python memory and in every library the worker loads, next to code
  evaluators, and egress policy and usage accounting would be the
  worker's to get right.
- **A separate proxy service or sidecar.** Rejected for v1: one more
  process to deploy and secure, with the same code; the `api` role already
  holds the master key's decryption path and the queue.
- **LiteLLM, Portkey or Bifrost as the proxy.** Rejected for the reasons of
  ADR 0007 (supply chain, footprint); customers may still point a
  credential at their own gateway.
- **Signed one-time provider tokens.** Providers accept only their own
  keys, so a short-lived derived credential is not possible for
  OpenAI-compatible APIs in general.
