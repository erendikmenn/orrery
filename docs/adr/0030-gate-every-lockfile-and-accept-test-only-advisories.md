# 0030. Gate every lockfile and accept test-only advisories narrowly

- **Status:** Accepted
- **Date:** 2026-11-07

## Context

The OSV gate scanned five of nine tracked lockfiles. The four it missed serve
only tests, but that limits data exposure, not what a dependency's code can do.
`just check` installs these locks and starts processes in their environments, a
malicious package needs no reachable call to run, and in CI the same job later
holds a provider key in its nightly step.

Scanning every lock found two packages. pydantic-ai-slim 2.0.0 had fixes and was
pinned only because it shared an environment with LlamaIndex's OpenAI SDK <3
integration. chromadb 1.5.9 has four CVEs with no fixed release. CrewAI requires
`chromadb~=1.5.9` and imports it at load time.

## Decision

- The blocking OSV gate scans every tracked lockfile. There is no report-only
  tier. A tracked lockfile outside the table fails the tests.
- Pydantic AI moves to its own lab lock at a current release.
- Accepted test-only advisories are a new category, separate from false
  positives: the package is affected and the risk is tolerated in one test
  environment. The gate enforces an entry from scanner data, so it does not rely
  on a promise.
- An entry requires all of the following:
  1. No fixed version exists.
  2. The package cannot be removed without breaking the framework under test.
  3. The entry lists packages that must stay absent from the lock, and without
     them the advisory's described attack cannot run.
  4. The lock belongs to a project under `python/lab/` with no runtime
     dependencies and `package = false`.
  5. The entry has a review date at most three months out.
- An entry names one lockfile, ecosystem, package, exact version and CVE set.
  OSV records match by ID or alias.
- The gate fails on any of these:
  - another lockfile, version or CVE
  - a `fixed` event on an accepted record
  - a required-absent package entering the lock
  - an entry that matches nothing, or a CVE of an entry that no longer appears
  - a passed review date
- A fix that cannot be locked needs a superseding ADR, not an edited date.
- There are no severity exceptions.
- Reports never show plain `passed` while an entry is in use.

## Consequences

The gate can turn red with no repository change, on a date or on new OSV data.
Live OSV queries already behave this way. Before the repository opens to outside
contributors, decide how a review date affects their builds.

chromadb stays installed on developer machines, and its `chroma` command stays
in that venv. The first entry is `chromadb 1.5.9` in
`python/lab/envs/crewai/uv.lock`, recorded in
[`docs/supply-chain.md`](../supply-chain.md#accepted-test-only-advisories). It
includes a CVSS 10.0 advisory. Whether Chroma's Rust server shares the two
authorization CVEs was not established; nothing in the repository starts it.

Pydantic AI 2.66.0 has run against a stub provider only. It is not re-admitted
until one real-model cycle passes, which needs a tool-capable provider key.

## Alternatives considered

- **Keep the lab locks outside the gate.** Code that `just check` installs would
  stay unscanned.
- **Add the locks report-only.** A new critical or malicious package would pass,
  and it creates a weaker tier than the blocking rule.
- **Add every lock with no exceptions.** Not achievable while CrewAI stays:
  chromadb has no fix and CrewAI does not import without it.
- **A runtime check as the protection.** `fastapi` is not in the lock, so "no
  fastapi" cannot fail, and `uvicorn` is, so a check on it fails with no Chroma
  involved. Lock facts carry the protection. A runtime tripwire stays in key-free
  lab children only, because `just check` must not import these packages.
- **A fake chromadb, a patched wheel or an older chromadb.** The first two stop
  the lab running CrewAI's real load path. An override contradicts
  `chromadb~=1.5.9`, and the advisories reach back to 0.4.17.
- **Drop CrewAI from the lab.** It removes a requested framework family.
- **Accept the Pydantic AI advisories too.** Fixes exist.
- **Pin pydantic-ai-slim 1.107.7 in the shared environment.** Every advisory has
  a 1.x fix, but that is a major downgrade onto a maintenance line, further from
  the release users run.
- **An advisory review date.** An exception that cannot expire is not an
  exception. It stays a hard stop, with a flag in every report 30 days ahead.
