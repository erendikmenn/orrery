# 0046. Accept an advisory with no fix, for a limited time

- **Status:** Accepted
- **Date:** 2026-12-23
- **Extends:** [0030](0030-gate-every-lockfile-and-accept-test-only-advisories.md)
  (which allows accepted advisories in isolated lab locks only)

## Context

`scripts/check.sh` runs the dependency audit before the unit tests, so one
advisory stops everything after it in CI. Four packages have advisories and no
release without them. Read on 2026-12-23:

| Package | What the advisory says | Who needs it | Shipped |
| --- | --- | --- | --- |
| `orjson` 3.13.0 | Four vulnerabilities, one of them critical: heap overflows in `dumps`, a key mix-up and a use after free in `loads` | `langsmith`, `langgraph-sdk`, `chromadb` | No: end-to-end, lab, oracle and reality tests |
| `pillow` 13.0.0 | Integer division in `ImageMath` can crash the process | `llama-index-core`, `smolagents` | No: lab tests |
| `chrono` 0.4.46 | Nobody maintains it | `clickhouse`, `object_store`, orrery's own crates | Yes |
| `humantime` 2.4.0 | Nobody maintains it, because it wraps `chrono` | `object_store` | Yes |

All four are the newest releases. 0030 rules out an entry for a lock outside
`python/lab/`, so the gate could only turn green by removing the LangSmith SDK
from the tests that prove orrery works with it, or the storage clients from the
product.

## Decision

The gate gets a second table, `ACCEPTED_NO_FIX`. It widens where an advisory can
be accepted and narrows what can be, by whether orrery ships the package:

- **Shipped (the Rust locks): only a note that a crate is unmaintained.** A
  vulnerability, or an unsound crate, always blocks, on an accepted crate too.
- **Not shipped (the Python locks): a vulnerability may be accepted**, if the
  package is not among what an installed `orrery-worker` brings in.
- **npm: nothing.** The UI is shipped, and no entry was needed.

An entry names one lockfile, ecosystem, package, exact version, the CVE or
RUSTSEC ids, and a review date: at most **one month** out for a vulnerability and
**three months** for an unmaintained note. One table serves OSV and cargo-deny,
so `deny.toml` keeps an empty `ignore` list.

The gate fails, as in 0030, on another lockfile, version or id; on a fix; on an
entry or id that matches nothing; and after the review date. Reports say
`passed_with_accepted` and list the entries.

A record can name a fix that came before the bug returned. `orjson` fixed one of
its overflows in April 2023 and brought it back in July 2024, and the record names
both commits. An entry lists such a commit by hash; any other fix still blocks.

A review ends in one of three ways: the package is updated, it is replaced, or a
person decides again and says why here.

## Consequences

- CI can run what comes after the audit again.
- **Tests run a JSON library with known memory errors.** It reads and writes the
  tests' own data and what model providers answer. It is on developer machines
  and in CI, where a later nightly step holds a provider key. The entry does not
  say this is safe, only that it is tolerated for a month.
- An unmaintained note names no defect, so waiting for `clickhouse` and
  `object_store` to move is reasonable. `chrono` had a release on 2026-12-10,
  after its advisory. If they have not moved at the review, orrery's own use of
  `chrono` can be replaced first.
- OSV does not always record a fix as one: GitHub's records end at
  `last_affected`. A new release can appear and the gate stay green until the
  review, which is why a vulnerability gets one month.
- The gate turns red on 2027-01-24 with no change in the repository, unless the
  entries are gone by then.

## Alternatives considered

- **Take the audit out of `check`.** The tests would run, and a new critical
  advisory would be one red job among others.
- **`ignore` in `deny.toml` and `IgnoredVulns` in `osv-scanner.toml`.** The first
  has no date, and neither can tell a note from a vulnerability later found in
  the same package.
- **Go back to an older `orjson`.** 3.11.9 has three of the four.
- **Accept by severity.** 0030 rejected it, and the critical one is among these.
- **Replace `chrono` now.** It stays in the lock through `clickhouse` and
  `object_store`, so the gate would not change.
