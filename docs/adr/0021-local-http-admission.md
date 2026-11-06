# 0021. Admit local HTTP by authority and browser origin

- **Status:** Accepted
- **Date:** 2026-10-29

## Context

Campaign decision D3 preserves keyless local SDK development while requiring
protection against browser writes and DNS rebinding. Loopback binding alone
does not authenticate an HTTP Host. Multipart requests can be browser simple
requests, so CORS response headers alone cannot prevent their side effects.

## Decision

Before body processing, local HTTP listeners validate authority and any Origin.
Allow the listener's loopback address and localhost at its exact port; explicitly
configured public URLs add their authority and origin. Additional browser origins
require `ORRERY_HTTP_ALLOWED_ORIGINS`. Reject malformed, duplicate, conflicting
or unconfigured authority and absent-from-allowlist origins with 403, including
`Origin: null`. Missing Origin remains valid for native SDKs. Forwarded headers
are not trusted. The policy includes dedicated metrics listeners and applies
even when the caller supplies an API key.

## Consequences

A local UI on another port needs an explicit origin configuration. Reverse
proxies must preserve an admitted authority; public URL configuration does not
bypass the check. API-key mode retains its authenticated deployment boundary.
This is an admission contract; CORS support is separate.

## Alternatives considered

- **Require local API keys.** Breaks the intended local SDK experience.
- **Rely on loopback binding or CORS.** Does not prevent ambient browser writes.
- **Trust forwarded hosts.** Allows callers to invent the authority checked by
  the gate and used for signed attachment links.
