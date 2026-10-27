# 0011. License exceptions for isbot and typing_extensions, and automated license checks

- **Status:** Accepted
- **Date:** 2026-10-27

## Context

[ADR 0009](0009-dependency-license-policy-and-private-first-repo.md) allows
only an explicit list of permissive licenses and requires every other license
to be recorded as an exception in an ADR or replaced. It left one open
question: two dependencies already in the lockfiles have unlisted licenses.

- `isbot` (npm, **Unlicense**): a runtime dependency of
  `@tanstack/react-router`, which the UI's router needs. It is not in the
  built bundle today (tree-shaken), but it is installed and could be.
- `typing_extensions` (PyPI, **PSF-2.0**): required by `mypy`, `pydantic`,
  `pydantic-core`, `referencing` and `typing-inspection`, and so by the
  pinned `langsmith` SDK of the end-to-end tests. It cannot be removed
  without dropping pydantic and mypy.

Both licenses are permissive, OSI-approved and without copyleft: the
Unlicense is a public-domain dedication with a permissive fallback, and
PSF-2.0 permits use, modification and redistribution with a notice. Neither
constrains orrery's own future license or a hosted service.

ADR 0009 also planned automated enforcement (`cargo-deny` plus lockfile
license checks in `just lint` and CI), and none exists yet, so the next
unlisted license would pass unnoticed.

## Decision

- **Exceptions:** `isbot` under Unlicense and `typing_extensions` under
  PSF-2.0 are accepted. An exception names the package and its license; a
  different package with the same license still needs its own decision.
- **Enforcement:** a repository tool, `python/tools/check_licenses.py`, run
  by `just lint` (`scripts/check.sh`) and therefore by CI, checks every
  third-party package of all three ecosystems against ADR 0009's allowlist
  and these exceptions:
  - Rust: every package from `cargo metadata --locked` with a source (the
    SPDX `license` field; a crate with only a license file fails);
  - Python: every distribution installed from `python/uv.lock` (PEP 639
    `License-Expression`, else the license classifiers);
  - UI: every package reported by `pnpm licenses list --json`
    (dependencies and dev dependencies).
  SPDX expressions are evaluated as ADR 0009 says (`OR` needs one allowed
  option, `AND` needs all). Anything unknown or not allowed fails the check
  with the package and its license.

## Consequences

- Adding a dependency with an unlisted license fails `just lint` locally and
  in CI, instead of relying on review.
- One tool covers Rust, Python and npm with the same allowlist and needs no
  extra installation (`cargo-deny` would cover Rust only and must be
  installed separately in CI).
- License metadata is sometimes vague (a classifier "BSD License" without a
  version); the tool maps the common classifier names to SPDX ids and fails
  on what it cannot map, which may need a mapping update now and then.

## Alternatives considered

- **Replace `isbot`.** Not possible without replacing TanStack Router, whose
  React integration imports it.
- **Replace `typing_extensions`.** Not possible: pydantic and mypy require it.
- **`cargo-deny` for Rust plus separate npm and Python tools.** Rejected for
  now: three tools and configurations for one allowlist; `cargo-deny`'s
  advisory and ban checks remain an option later.
