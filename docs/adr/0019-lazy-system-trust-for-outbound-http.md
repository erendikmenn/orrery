# 0019. Lazy system trust for outbound HTTP

- **Status:** Accepted
- **Date:** 2026-10-29

## Context

macOS can transiently refuse to read all three trust settings domains
with OS error -36. Loading roots when constructing the S3 client therefore
breaks even local HTTP stores and tests that never open a TLS connection.
The LLM client's process-wide cache avoids concurrent loads within that
client, but permanently caches a first failure and does not coordinate
with the blob client.

## Decision

Share a small `orrery-tls` connector between outbound blob and LLM clients.
Construction and plain HTTP connections do not access platform roots.
The first HTTPS connection loads native roots on Tokio's blocking pool.
A process-wide lock serializes platform reads, including a read whose
async caller timed out. Cache only successful loads; subsequent HTTPS
connection attempts retry failures. Existing request timeouts bound how
long callers wait. No retry downgrades HTTPS to HTTP.

Use the existing rustls/ring and rustls-native-certs dependencies, with
rustls's default chain, validity, signature and hostname verification.
If no roots can be loaded, fail the HTTPS connection before sending any
HTTP request. Do not install a permissive verifier or bundle roots.
The TCP connector still owns DNS resolution and egress policy.

## Consequences

- Local startup and plain HTTP stores work during trust-store outages.
- Successful loads are shared by both clients until process restart;
  trust-store changes require restart, as with the previous LLM cache.
- The first HTTPS connection pays the loading cost. A failed read does
  not poison the process: the next attempt can recover.
- Platform reads are blocking OS calls and cannot be cancelled; their
  lock remains held until they finish, preventing overlapping reads.
- This does not change sqlx's independent Postgres TLS implementation.

## Alternatives considered

- **Retry during construction.** Still makes HTTP-only startup depend
  on a platform service it does not need.
- **Cache a failed load or use an empty store as fallback.** Permanent
  failure prevents recovery without restart. An empty explicit test
  store is supported, but never used as native-trust fallback.
- **Disable certificate verification.** Unacceptable: exposes provider
  keys and stored data to interception.
- **Bundle public roots.** Changes operator trust semantics and the
  available bundle's license is outside the repository policy.
