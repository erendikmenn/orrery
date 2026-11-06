# 0029. Take attachment URL origins from configuration outside local mode

- **Status:** Accepted
- **Date:** 2026-11-06

## Context

[ADR 0021](0021-local-http-admission.md) gates request authority in local mode
only: API-key mode keeps its authenticated deployment boundary. Attachment URLs
are absolute, so without `ORRERY_PUBLIC_URL` they took their origin from the
request. In API-key mode that made the origin of a signed link whatever the
`Host` header said, which security control SEC-013 refuses: a shared cache or a
proxy that forwards `Host` can hand another client a link to a foreign host.

A general `Host` gate in API-key mode would solve this but costs more than it
protects. The process does not know the names a load balancer gives it, and
health probes commonly address it by pod IP.

## Decision

Outside local mode the request never supplies a URL origin. The base of
attachment URLs is `ORRERY_PUBLIC_URL`, else the HTTP listener's own origin, on
loopback when it listens on every address. A process in API-key mode that is
not bound to loopback and has no public URL logs a warning at startup. Local
mode is unchanged: its authority has passed admission, so the request's scheme
and host remain the default base.

## Consequences

A deployment reached through another name must set `ORRERY_PUBLIC_URL`, or its
SDKs fail to download attachments (they log a warning and go on; reads of the
runs and examples still work). No request can steer a link to a foreign host, so
nothing else in API-key mode depends on `Host`.

## Alternatives considered

- **Gate `Host` in API-key mode too.** Breaks probes and proxies that were never
  configured, for a value used in one place.
- **Require `ORRERY_PUBLIC_URL` in API-key mode.** Refuses to start for a key
  check that needs no links.
- **Answer 421 when `Host` is unknown.** Fails whole run reads for a link that
  only some of them carry.
