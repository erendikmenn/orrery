# Supply-chain checks

`just lint` and the CI check job run actionlint 1.7.12 and zizmor 1.31.1
against every `.github/workflows/*.yml` / `*.yaml` file. Action references
are immutable full commit SHAs with their upstream version in a comment.
The Rust toolchain action has no versioned release; its comment records the
master snapshot's selected Rust version. Checkout does not persist credentials.

Both tools are MIT licensed:
[actionlint](https://github.com/rhysd/actionlint/blob/v1.7.12/LICENSE.txt),
[zizmor](https://github.com/zizmorcore/zizmor/blob/v1.31.1/LICENSE).
`python/tools/security_tools.json` records release URLs, archive members and
SHA-256 digests from the upstream GitHub release metadata (reviewed 2026-10-29).
Only macOS arm64, Linux x86_64 and Linux arm64 have reviewed downloads, matching
the development machines and CI; the Linux arm64 pins came with `5ba61bf`
(reviewed 2026-11-06). Unsupported platforms fail explicitly.

Downloads and executables stay in ignored `target/security-tools/`. Every use
checks the archive checksum and verifies the cached executable against the
archive member, or checks the executable's checksum for standalone downloads.
There is no system installation, compiler build or container
image. Updates require reviewing the upstream release/license and changing
the version, URL and digest together. Download, integrity and tool failures
fail the gate. Provider, application and GitHub credentials are removed from
the scanners' child environments.

Zizmor runs offline with its default audits and failure thresholds; it does not
make authenticated GitHub requests. Actionlint's optional external ShellCheck
and Pyflakes integrations are disabled, so results do not depend on unpinned
programs found on PATH. This is workflow/schema/security linting, not a claim
to run those optional script analyzers. Each invocation prints wall-clock time;
cached workflow linting measured 0.19 seconds locally on macOS arm64.

## Secret scanning

`just secrets` runs the MIT-licensed
[gitleaks CLI 8.30.1](https://github.com/gitleaks/gitleaks/blob/v8.30.1/LICENSE),
verified by the same committed SHA-256 manifest. CI runs it after `just check`
with `fetch-depth: 0`; shallow repositories fail instead of claiming a complete
history scan. No gitleaks Action, proprietary EULA or license key is involved.

The source-tree scan includes tracked files (including edits) and untracked,
non-gitignored files from `git ls-files`. Deleted files and symlink targets are
not followed. Ignored dependency/build directories, local `.env` files, runtime
data and reports are not source inputs; this gate does not replace the campaign's
artifact/log/encoded-canary scans. A temporary hardlink snapshot under `target/`
keeps source files unchanged and avoids copying potential secret values. It is
removed on completion. The history scan covers all commits reachable from all
local refs with `--all --full-history`, including deleted files and other branches.

Any finding or scanner failure fails the gate. Gitleaks redacts matches before
returning its report through an in-memory pipe. The wrapper prints only file,
line, column and the SHA-256 of the finding fingerprint, never a match, source
line, author email or commit message. It does not write finding reports to disk.
Inline `gitleaks:allow` comments and `.gitleaksignore` suppressions are disabled.
The committed `.gitleaks.toml` extends upstream rules and permits only the exact,
obviously fake `orrery-dev` password; no path or commit is exempted.

The real-CLI regression test plants an unregistered synthetic GitHub token,
requires detection in an untracked source file, commits and deletes it in an
isolated temporary repository, then requires detection in history alone. It
also checks that diagnostic output contains no token. Scanner integrity and
environment tests run in ordinary pytest. Initial tree/history scanning took
3.16 seconds locally, including the gitleaks download.

## Forbidden dependencies

`just lint` runs `python/tools/check_dependencies.py` over every tracked or
untracked, non-ignored dependency declaration in the repository, not a fixed
workspace list. It rejects case-insensitive `litellm` and `pypdfium2` anywhere
on a non-comment line, including transitive lock entries, entries behind a
marker, aliases and dependency URLs, and names the match in its message. Whole
lines beginning with `#` are policy comments, not declarations. Dependency-file
symlinks fail rather than redirecting the scan outside the repository.

Covered names include Cargo and Python manifests, `package.json`, all `.lock`
and `.lockb` files, `*-lock.json/yaml/yml`, requirements/constraints `.txt` and
`.in` lists, setup files and conda environment manifests. This includes root,
harness, Python, UI and JS e2e projects and automatically covers future compat
projects using these formats. Build outputs and installed dependency trees
remain outside the source scan. A new dependency format must extend the guard
and its tests before adoption. Image dependency inspection remains a later
campaign step; this source guard does not claim to inspect container contents.

## Dependency advisories and bans

`just lint` (and therefore `just check` / CI) and the standalone `just audit`
run checksum-pinned [cargo-deny 0.20.2](https://github.com/EmbarkStudios/cargo-deny/tree/0.20.2)
under its [MIT license](https://github.com/EmbarkStudios/cargo-deny/blob/0.20.2/LICENSE-MIT)
(alternatively Apache-2.0). Both Cargo workspaces use the root `deny.toml`,
`--locked --all-features`, all targets and development dependencies. Only
`advisories bans` are selected; `check_licenses.py` remains the license gate.
The RustSec database is refreshed from its upstream Git repository each run,
so results can change without a lockfile change. Registry indexes are also
checked for yanked versions; an index failure is promoted to an error.

The policy blocks Rust vulnerability, notice, unmaintained and unsound
advisories, yanked releases, forbidden crates and wildcard dependencies.
Local path dependencies may omit versions. Duplicate crate versions warn:
multiple semver generations are expected in independent upstream dependency
graphs, and duplication by itself does not establish a security defect.
Cargo-deny has no advisory ignores; the gate itself accepts the unmaintained notes
listed [below](#accepted-for-lack-of-a-fix). Tool/download/query failures, malformed reports,
missing summaries and inconsistent exit statuses fail the gate.

The existing MIT-licensed pnpm 12.15.0, pinned in all three `packageManager`
fields, audits `ui/`, `js/e2e/` and `js/lab/`, including development
dependencies. Every advisory severity is reported without blocking;
registry/query failures still block. OSV findings for those same lockfiles block
as described below; pnpm remains an additional registry report. No audit command
runs automatic fixes.

### OSV lockfile gate

`just audit` and the audit step of `just lint` run Google's external
[OSV-Scanner 2.7.0](https://github.com/google/osv-scanner/releases/tag/v2.7.0),
whose [Apache-2.0 license](https://github.com/google/osv-scanner/blob/v2.7.0/LICENSE)
was verified at that tag. The committed binary SHA-256 pins for macOS arm64, Linux
x86_64 and Linux arm64 match both GitHub release metadata and the release's
`osv-scanner_SHA256SUMS`. The same downloader used for gitleaks verifies the
binary on every use. Only one executable copy is cached, avoiding an extra
53 MiB download copy. It is not a Python, Rust or Node project dependency.
pip-audit and its dependencies remain absent; no license exception was added.

One invocation explicitly scans every tracked lockfile: `python/uv.lock`, the
isolated Python locks (`python/lab/uv.lock`, `python/lab/envs/crewai/uv.lock`,
`python/lab/envs/pydantic-ai/uv.lock`, `python/oracle/live/uv.lock`), the three
pnpm lockfiles (`ui/`, `js/e2e/`, `js/lab/`) and both Cargo lockfiles (root and
`harness/`). Test-only locks are gated like product locks: `just check` installs
them and starts processes in their environments, and a malicious package needs
no reachable call to run. A tracked lockfile missing from `OSV_LOCKFILES` fails
the tests. This includes locked development and transitive dependencies. No recursive source
walk, dependency installation/resolution, call analysis or build-script
execution is requested. OSV queries the live public vulnerability database;
dependency names and versions are sent to that service. No offline database
download is needed in CI. The fixed `osv-scanner.toml` overrides directory-local
configs and contains no suppressions or package overrides.

All OSV vulnerabilities block regardless of severity or fix availability,
matching cargo-deny's vulnerability policy. The exceptions are the exact accepted
advisories below: the test-only ones, which
[ADR 0030](adr/0030-gate-every-lockfile-and-accept-test-only-advisories.md)
limits to isolated lab locks, and those with no fix, which
[ADR 0046](adr/0046-accept-an-advisory-with-no-fix-for-a-limited-time.md) limits in
time. Exit codes other than 0/1, malformed
output, missing/duplicate/unexpected lockfile results, empty package sets and
inconsistent result/exit statuses also block. `--all-packages` provides positive
evidence that every required input was scanned; each report lists its package
count. `--all-vulns` and disabled call analysis prevent automatic reachability
filtering; the reviewed entries below are the only human exception.
License checks remain exclusively with `check_licenses.py`.

A package can stay out of the build and still be locked. `sqlx-sqlite` and its
`libsqlite3-sys` were locked only because `sqlx` names them as optional, and
orrery compiles no SQLite. [`vendor/sqlx-sqlite-absent`](../vendor/sqlx-sqlite-absent/README.md)
replaces `sqlx-sqlite` through `[patch.crates-io]`, so they are not in `Cargo.lock`
and anything that starts building SQLite fails to compile. This is not a suppression:
the gate is unchanged and still scans the whole lock.

There is one exact false-positive classification, reviewed 2026-10-29:
`crates.io / block-buffer / 0.10.4 / GHSA-qwgh-2vcv-g2f7`. The
[maintainer's advisory](https://github.com/RustCrypto/utils/security/advisories/GHSA-qwgh-2vcv-g2f7)
states `>=0.11.0,<0.12.1`, whereas the
[OSV import](https://osv.dev/vulnerability/GHSA-qwgh-2vcv-g2f7) incorrectly starts
at version 0. The [0.10.4 implementation](https://github.com/RustCrypto/utils/blob/block-buffer-v0.10.4/block-buffer/src/lib.rs)
stores the cursor separately from the buffer, unlike the affected inline
cursor implementation. The wrapper reports this tuple as `not_affected`;
the scanner still returns it, and no package or advisory is globally ignored.
Other versions and other advisories still block, with regression tests for
both cases. Remove this classification when OSV corrects its affected range.

### Accepted test-only advisories

An accepted advisory is not a false positive: the package is affected, and
[ADR 0030](adr/0030-gate-every-lockfile-and-accept-test-only-advisories.md)
records why the risk is tolerated in one test environment. An entry names one
lab lockfile, ecosystem, package, exact version, the CVEs it covers, the packages
that must stay absent from that lock, and a review date. OSV records match by ID
or alias, so a second record for the same CVE stays accepted and is reported.

The gate fails on another lockfile, version or CVE; on a `fixed` event on an
accepted record; when a required-absent package enters the lock; when an entry,
or one of its CVEs, matches nothing; and after the review date. Reports flag an
entry 30 days before that date. Product locks cannot have these entries, and there
are no severity exceptions.

The current entry was reviewed 2026-11-07, with review by 2027-02-07:
`python/lab/envs/crewai/uv.lock / PyPI / chromadb / 1.5.9 / CVE-2026-45829,
CVE-2026-45830, CVE-2026-45831, CVE-2026-45833`. Required absent: `fastapi`,
`sentence-transformers`, `transformers`, `torch`, `fastembed`,
`instructorembedding`, `text2vec`, `open-clip-torch`. Without `fastapi`, Chroma's
Python HTTP server cannot be imported. Without the model loaders, a collection
configuration cannot load remote model code. No lab code imports Chroma, and a
CrewAI lab run fails if a Chroma client API was loaded. These are limits on this
environment, not a claim that the code is safe: `chromadb` stays installed, and
nothing in the repository starts its `chroma` command.

### Accepted for lack of a fix

[ADR 0046](adr/0046-accept-an-advisory-with-no-fix-for-a-limited-time.md) lets the
gate accept an advisory for a limited time when no release fixes it. In the Rust
locks, which orrery ships, that is only a note that a crate is unmaintained. In the
Python locks it can be a vulnerability, in a package the installed worker does not
bring in, for at most a month. The gate fails on the same changes as for the
test-only entries. Reviewed 2026-12-23:

| Package | Lockfiles | Issues | Review by |
| --- | --- | --- | --- |
| `chrono` `0.4.46` | `Cargo.lock`, `fuzz/Cargo.lock`, `harness/Cargo.lock` | RUSTSEC-2026-0543 | 2027-03-23 |
| `humantime` `2.4.0` | `Cargo.lock`, `fuzz/Cargo.lock` | RUSTSEC-2026-0542 | 2027-03-23 |
| `orjson` `3.13.0` | `python/lab/envs/crewai/uv.lock`, `python/lab/envs/pydantic-ai/uv.lock`, `python/lab/uv.lock`, `python/oracle/live/uv.lock`, `python/uv.lock` | CVE-2026-111182, CVE-2026-111186, CVE-2026-111189, CVE-2026-120506 | 2027-01-23 |
| `pillow` `13.0.0` | `python/lab/uv.lock` | CVE-2026-137940 | 2027-01-23 |

To review an entry, look for a newer release first: GitHub's records do not always
say that one fixes the issue.

### Gate tests and reports

The execution regression test calls the real checksum-verified OSV binary on
copies of every gated lockfile, using a tiny temporary offline database with a
synthetic Python advisory. It requires the entire audit gate to fail, then
removes that advisory and requires success with every input represented.
A second test runs the binary on an aliased advisory and requires it to be
accepted with the scanner's own severity.
Only the unrelated cargo-deny/pnpm commands are stubbed in that test. OSV
queries require no network in the test after the initial binary download.

Reduced machine-readable reports are rewritten under ignored
`target/security-reports/` and printed in CI: check counts, advisory IDs,
package names and severities, without raw source snippets or registry errors.
OSV's `osv.json` also records scanned sources, the exact false-positive
classification, and each accepted issue with its CVE or RUSTSEC id, advisory IDs,
highest severity and review date. A run that uses an accepted issue reports
`passed_with_accepted`, never `passed`. Prior reports (including the retired blocked Python record)
are deleted before each invocation. No additional CI artifact Action or
container is needed. On macOS arm64, warm auditing measured 4.68 seconds,
versus 2.88 seconds before OSV (about 1.8 seconds added). Warm tree/history
scanning took 1.56 seconds; workflow linting took 0.19 seconds. The five scanner
binaries, archives and RustSec database occupy 137 MiB. These are local measurements, not Linux CI
benchmarks; initial network/database population depends on runner connectivity.
