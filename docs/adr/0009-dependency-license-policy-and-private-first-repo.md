# 0009. Dependency license policy and a private-first repository

- **Status:** Accepted; its open question on `isbot` and `typing_extensions`
  and its planned enforcement are decided by
  [0011](0011-license-exceptions-and-automated-license-checks.md)
- **Date:** 2026-10-27

## Context

orrery is private today (a private GitHub repository with no license file),
and it may be open-sourced later, offered as a hosted multi-tenant SaaS, or
both. Every one of those futures is constrained by the licenses of what orrery
depends on:

- Copyleft dependencies (GPL, AGPL) would force orrery's own license choice
  and raise flags in customer and investor due diligence.
- Source-available licenses (Business Source License, SSPL, Elastic License,
  FSL) forbid some competing or hosted uses. Several infrastructure projects in
  this space use them: Restate's server (BSL 1.1), Inngest's server (SSPL),
  HashiCorp Vault and Terraform (BSL), Phoenix (ELv2), OpenObserve's community
  edition (AGPL).
- License changes happen: HashiCorp, Redis and Elastic relicensed, which led to
  forks (OpenTofu, Valkey, OpenSearch). MinIO entered maintenance mode in
  December 2025.
- The research report's recommendation for orrery's own eventual license is
  the category's current best practice (Langfuse): a permissive core
  (Apache-2.0), commercial features in a separate `/ee` directory, DCO for
  contributions, and deciding between Apache-2.0 and AGPL before the first
  external contribution, because relicensing contributions later needs a CLA.

"BSL" is ambiguous: the Business Source License (SPDX `BUSL-1.1`) is
source-available, while the Boost Software License (SPDX `BSL-1.0`) is
permissive.

## Decision

### Dependency licenses

- **Allowlist.** Code that orrery links, bundles or ships (Rust crates, Python
  packages, UI packages, and dev tooling in the lockfiles) must be available
  under at least one of: MIT, Apache-2.0 (including the LLVM exception),
  BSD-2-Clause, BSD-3-Clause, ISC, MPL-2.0, Unicode (Unicode-3.0,
  Unicode-DFS-2016), Zlib, CC0-1.0. For SPDX expressions, `OR` needs one allowed
  option and `AND` needs all parts allowed.
- **Never allowed:** AGPL, GPL and LGPL (static linking makes LGPL compliance
  impractical for a Rust binary), SSPL, the Business Source License
  (`BUSL-1.1`), the Elastic License, other source-available licenses (FSL,
  RSAL, Commons Clause), and packages with no license.
- **Unlisted permissive licenses** (for example Unlicense, PSF-2.0, the Boost
  Software License `BSL-1.0`, CDLA-Permissive-2.0, the OpenSSL license) are not
  allowed by default. Each needs an explicit, recorded exception in an ADR, or
  the dependency is replaced or a feature that avoids it is chosen.
- **Services orrery requires** are held to the same standard. ClickHouse is
  Apache-2.0. The PostgreSQL server is under the PostgreSQL License, a
  BSD-style permissive license, which is accepted here for the database
  server orrery connects to. Third-party container images run unmodified for
  local development are out of scope; images that orrery publishes later must
  comply, including their base layers.
- **Check before adding** any dependency (AGENTS.md already requires this).
  Automated enforcement is planned: `cargo-deny` with this allowlist for Rust,
  and license checks over `python/uv.lock` and `ui/pnpm-lock.yaml`, run by
  `just lint` and CI.

### State of the lockfiles on 2026-10-27

- Rust: compliant. `ryu` is `Apache-2.0 OR BSL-1.0` (Boost) and is used under
  Apache-2.0.
- UI: compliant except `isbot` (Unlicense), a runtime dependency of
  `@tanstack/react-router`.
- Python: compliant except `typing_extensions` (PSF-2.0), a dev-only
  dependency of `mypy`.
- **Open question:** accept `isbot` (Unlicense) and `typing_extensions`
  (PSF-2.0) as recorded exceptions, both being permissive, OSI-approved and
  without copyleft, or replace them. Until decided, no new dependency may add
  another unlisted license.
- To watch: enabling sqlx's rustls TLS features may pull in `webpki-roots`
  (CDLA-Permissive-2.0) or `aws-lc-sys` (which includes OpenSSL-licensed code);
  prefer feature combinations that avoid them or record an exception.

### Private-first repository

- The repository stays private, with no `LICENSE` file, until a deliberate
  open-sourcing decision. Packages stay unpublished (`publish = false` in
  Cargo, `"private": true` for the UI).
- Everything is committed as if the history will become public: no secrets,
  credentials, customer data or private research notes (`reports/` and
  `research_notes/` stay gitignored). History is never rewritten to remove
  mistakes after the fact; mistakes are prevented by review and by rotating any
  exposed secret.
- External contributions are not accepted before the open-source license is
  chosen.
- **Open question:** the license if orrery is open-sourced. The default
  candidate is the research report's recommendation: Apache-2.0 for the core
  and SDK-facing code, commercial features in `/ee`, DCO for contributions;
  AGPL remains the alternative if hosted clones are the main concern.

## Consequences

- Any future license for orrery (Apache-2.0, MIT, AGPL, or a commercial
  license) remains possible, and a hosted SaaS is not restricted by
  dependencies.
- Some otherwise attractive components are off the table (Restate, Inngest,
  Vault, Terraform CLI as a dependency, AGPL observability tools) or must be
  replaced by permissive equivalents (OpenTofu, OpenBao).
- Each new dependency costs a license check, and some transitive dependencies
  will need exception decisions; the two current ones are listed above.
- Writing every commit as if public costs some discipline but makes a later
  open-sourcing a visibility change rather than a history cleanup.

## Alternatives considered

- **Denylist instead of allowlist.** Rejected: new and unusual licenses would
  pass silently.
- **Allow every OSI-approved permissive license automatically.** Rejected for
  now: the explicit list keeps reviews simple, and the exception process
  covers the rare unlisted permissive license.
- **Allow weak copyleft broadly (LGPL, EPL).** Rejected: compliance with static
  linking is impractical for a Rust binary. MPL-2.0 is allowed because its
  obligations are file-scoped.
- **Open-source from day one.** Rejected: APIs and schemas are unstable, the
  license choice (Apache-2.0 versus AGPL) is not made yet, and accepting
  contributions before that choice would constrain it.
- **A source-available license for orrery itself** (BSL, ELv2 or FSL).
  Rejected as a direction: the direct open-source competitor (Langfuse) is MIT,
  and source-available relicensing has repeatedly cost projects community trust.
