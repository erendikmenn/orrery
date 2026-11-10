# 0020. Test-only dependency and fixture license exceptions

- **Status:** Accepted; amends ADR 0011
- **Date:** 2026-10-29

## Context

The user approved campaign decision D14 on 2026-10-29. The campaign needs
numpy and Pillow for test applications and data conversion, plus licensed
third-party test data. ADR 0009's shipped-code allowlist remains unchanged.

## Decision

- Extend ADR 0011 with package-specific Python exceptions: **numpy / 0BSD**
  and **Pillow / MIT-CMU**, exclusively in test-only dependency groups.
  Neither package may enter shipped code through this exception.
- Recognize dependency groups named `test` and `e2e` as test-only. Determine
  scope from the locked dependency graph, including transitive dependencies.
  A dependency reachable from a project's runtime dependencies, optional
  runtime dependencies, build requirements, or any other group is not
  test-only. Unknown scope fails closed. Test apps that need the exceptions
  must put their dependencies in one of these groups; naming a project
  `test` or placing it in a test directory is insufficient.
- Allow **CDLA-Permissive-2.0** for downloaded test data only, never as a
  code-dependency exception or permission to commit that data.
- Allow **CC-BY-4.0** and **ODC-BY** for committed test fixtures with an
  accompanying `NOTICE` recording the source URL, author/attribution,
  license and any modifications. Preserve upstream notices and terms.
- Keep downloaded datasets out of git. Record their source, revision/hash,
  license and acquisition instructions in a fixture manifest. Other
  licenses still require an explicit decision. These permissions do not
  replace the campaign's PII screening and synthetic-data requirements.

## Consequences

The campaign can exercise data conversion and the admitted agent apps
without expanding the shipped dependency allowlist. License enforcement
must distinguish test-only transitive dependencies from dependencies shared
with production or general development tooling. The implementation follows
this decision in a separate tooling commit; this ADR does not claim it is
already enforced. Fixture notices and manifests accompany future fixtures;
this change adds no third-party data or dependency.

## Alternatives considered

- **Globally allow 0BSD and MIT-CMU.** Rejected: the approval is restricted
  to two named test dependencies, not all packages or shipped code.
- **Allow every package in a test directory.** Rejected: directory names do
  not prove a dependency is absent from the shipped dependency graph.
- **Keep the previous policy unchanged.** Rejected by the user's decision:
  it would exclude the approved test applications and converters.

## Amendment: Python ecosystem licenses and manual verification (2026-10-29)

The user approved **PSF-2.0** and **CNRI-Python** for dependencies proven to
belong exclusively to `test` or `e2e` groups, including their transitive
closure. These licenses remain disallowed for shipped dependencies and other
groups, except for the pre-existing named exceptions in ADR 0011. The same
conservative graph reachability rules above apply; a dependency shared with
runtime or build requirements cannot use the test-only permission.

When package metadata does not identify a readable SPDX license, verify the
actual license text by hand and record a reviewed table containing the
normalized package name, exact version, SPDX expression, source URL of that
license text, and verification date. The table supplies missing or unparseable
metadata, not permission to bypass the allowlist. A different package version
requires a new review before it can use this table, even if its metadata
becomes readable. Preserve upstream license notices. No LiteLLM dependency or
extra is authorized by this amendment.

This amendment unblocks dependency admission work; it does not claim that
framework applications or a timed lab run have already passed verification.

## Amendment: the CrewAI lab environment (2026-11-05)

CrewAI 1.15.33 lists `pdfplumber` as a hard dependency, which brings in
pypdfium2 5.14.0 with bundled FTL, IJG and libpng-2.0 notices. Those licenses
are not on the allowlist and this ADR does not add them. The only import of
`pdfplumber` in CrewAI is inside its PDF knowledge source, which the lab does
not use, so `python/lab/envs/crewai` declares
`exclude-dependencies = ["pdfplumber"]`. That removes `pdfplumber`,
`pdfminer-six`, pypdfium2 and Pillow from the lock, and the license checker
inspects the resulting environment like any other: 143 installed
distributions, no violations.

This is an environment that does not contain those packages, not a license
exception. Using a CrewAI PDF feature in the lab would need a new decision.
The environment stays test-only and has its own lock, so nothing changes for
shipped code or for the other lab applications.

## Amendment: guarding the CrewAI exclusion (2026-11-07)

The exclusion of `pdfplumber` stands. It is kept because no lab scenario parses
a PDF, and admitting it would add an unused native PDF engine (pypdfium2) to a
lock that the OSV gate does not cover, with a notice tree nobody has reviewed,
including the Anti-Grain Geometry 2.3 permission notice. Only CrewAI's
`PDFKnowledgeSource` imports `pdfplumber`, so a scenario that uses another
knowledge source does not reopen this decision. A scenario that parses PDFs
needs a new decision.

Two statements in the 2026-11-05 amendment need context. A fresh resolve now
selects pypdfium2 5.15.0, not 5.14.0. FTL, IJG and libpng-2.0 are still not on
the allowlist, but this exclusion does not keep those notices out of the lab:
Pillow 13.0.0 in `python/lab` bundles FreeType, libjpeg and libpng and carries
their notices, and the numpy wheels in both lab locks bundle libgfortran under
`GPL-3.0-or-later WITH GCC-exception-3.1`. The approvals above name only the
licenses in those packages' metadata, and the license checker reads only
metadata. Neither package is in a shipped lock. Whether an approval of a named
test-only package covers what its wheel bundles is an open question for the
project owner. This amendment does not answer it.

The exclusion is guarded as follows:

- `pypdfium2` is forbidden by name in every dependency declaration by
  `python/tools/check_dependencies.py`, whatever its metadata says. Admitting it
  needs a new decision.
- An excluded dependency is a reviewed fact. `python/tools/lab_exclusions.json`
  records the project, the excluded name, each requiring distribution with its
  exact version and exact requirement line, the modules the exclusion removes,
  the distributions to scan, the reviewed import sites and the verification
  date. A different requirer version needs a new review, as in the manual
  license table.
- `just lint` fails when a tracked `uv.lock` excludes a name with no row, when a
  row has no matching exclusion, when an excluded package is installed, when any
  `Requires-Dist` line naming an excluded package, under any marker or extra,
  differs from the reviewed lines, when a reviewed line no longer exists, or
  when a scanned distribution imports a removed module outside its reviewed
  sites, at module scope, or a reviewed site has disappeared. A file that is not
  yet Python, such as a project template, must not name a removed module.
- On push, CI's `crewai-env` job runs the unchanged lab crew against a scripted
  loopback server with no credentials, in a child process
  (`python/lab/checks/crewai_env.py`). An audit hook records every non-loopback Python socket
  resolve, connect and send, and an import finder every import of `pdfplumber`,
  `pdfminer`, `pypdfium2` or `pypdfium2_raw`, as it happens. A finder because the
  `import` audit event does not see `importlib.import_module`. The parent reads
  the record after the child exits, so work done at interpreter exit is
  included. Native-code sockets are not observed. The check moves into
  `just check` after its first green run on amd64: so far it has run only on
  arm64.
- A nightly canary, which never blocks a push, repeats the gate and the smoke
  against the latest CrewAI and its OpenInference instrumentation in a scratch
  copy. It uses no model and no key. It is the only guard that notices an
  upstream change before someone bumps the pin.

These guards show only that the environment loads and runs. They are not trace
evidence, they earn no credit toward any acceptance scenario, and `just lab`
remains the admission gate. A pin change needs a new review of the row and a new
lab admission. If upstream drops the requirement, remove the row and the
exclusion together.

## Amendment: what the canary calls latest (2026-11-07)

`uv lock` does not fail when a kept constraint rules out the newest release: it
backtracks to the newest one it can use. The canary kept the OpenTelemetry and
langsmith pins, so a CrewAI release that raised a floor above them left it green
on an old CrewAI, printed as the latest. Two changes close that:

- The canary lifts every pin in its scratch copy, so a release that needs more
  of a co-pinned package is run, not avoided. The scratch lock keeps preferring
  the versions it holds, so only what the release needs moves.
- `python/tools/check_canary_latest.py` fails the canary unless the scratch lock
  holds the release PyPI names as newest for CrewAI and for its OpenInference
  instrumentation. This covers what the first change cannot lift, such as the
  environment's Python bound, and a failure means upstream moved, like any other
  canary failure.

The environment's own pins do not change, and the canary still never blocks a
push.

## Amendment: retiring the last exclusion (2026-11-07)

"Remove the row and the exclusion together" holds for the last row too. An empty
`python/tools/lab_exclusions.json` is a valid table, and it excuses nothing: an
exclusion in any `uv.lock` still fails the gate for want of a row. With no
`exclude-dependencies` left in the CrewAI environment, the canary skips the gate,
which has no row to inspect, and still runs the smoke.

## Amendment: the mutation testing environment (2026-11-07)

mutmut 3.8.1 is BSD-3-Clause, but it needs libcst, whose 1.9.0 license text
puts some files derived from the standard library under PSF-2.0 and one
taken from dataclasses under Apache-2.0, beside MIT for the rest. Its package
classifier says only MIT, so `check_licenses.py` sees MIT; the reviewed row in
`manual_licenses.json` records the full expression and forces a new review on
any version change.

PSF-2.0 is allowed only for a dependency proven to belong to a `test` group,
so mutmut lives in `python/mutation`, an isolated project with its own lock
whose only dependencies sit in a `test` group, and not in `python/uv.lock`.
The license checker inspects that environment like the lab's. This uses the
existing permission and adds no license; nothing in this environment ships.
