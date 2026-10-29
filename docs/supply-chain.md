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
Only macOS arm64 and Linux x86_64 have reviewed downloads, matching this machine
and CI; unsupported platforms fail explicitly.

Downloads and executables stay in ignored `target/security-tools/`. Every use
checks the archive checksum and verifies the cached executable against the
archive member. There is no system installation, compiler build or container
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

## Forbidden dependency

`just lint` runs `python/tools/check_dependencies.py` over every tracked or
untracked, non-ignored dependency declaration in the repository, not a fixed
workspace list. It rejects case-insensitive `litellm` anywhere on a non-comment
line, including transitive lock entries, aliases and dependency URLs. Whole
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
There are no advisory ignores. Tool/download/query failures, malformed reports,
missing summaries and inconsistent exit statuses fail the gate.

The existing MIT-licensed pnpm 12.15.0, pinned in both `packageManager` fields,
audits `ui/` and `js/e2e/`, including development dependencies. Every advisory
severity is reported without blocking; registry/query failures still block.
This establishes the requested JavaScript advisory baseline without silently
performing dependency upgrades. Promotion of a severity to a blocking policy
is a separate reviewed change. No audit command runs automatic fixes.

**Python audit remains blocked, not clean:** adding pip-audit 2.10.1 failed
the existing license gate because its dependency chain
`cyclonedx-python-lib -> py-serializable -> defusedxml 0.7.1` requires PSF-2.0.
[pip-audit's dependency declaration](https://github.com/pypa/pip-audit/blob/v2.10.1/pyproject.toml)
requires CycloneDX >=5; even that oldest supported generation requires
defusedxml. The [defusedxml license](https://github.com/tiran/defusedxml/blob/v0.7.1/LICENSE)
is outside ADR 0009's allowlist, and ADR 0011's PSF exception applies only to
typing_extensions. The attempted dependency addition was removed. A reviewed,
package-specific license exception is required before pip-audit can be added;
no scanner downgrade, dependency omission or license-policy bypass is used.
The audit command always emits a `blocked-license-policy` Python record, so a
successful Rust/JS gate cannot be mistaken for a completed Python audit.
The intended Python policy is report-only advisories with operational failures
blocking, matching JavaScript; this is not implemented yet.

Reduced machine-readable reports are rewritten under ignored
`target/security-reports/` and printed in CI: check counts, advisory IDs,
package names and severities, without raw source snippets or registry errors.
Prior reports are deleted before each invocation. No additional CI artifact
Action or container is needed. On macOS arm64, warm Rust/JS auditing measured
2.88 seconds (3.64 seconds including the cargo-deny binary download with an
already populated RustSec cache). Warm tree/history scanning took 1.56 seconds;
workflow linting took 0.19 seconds. The four scanner binaries, archives and
RustSec database occupy 84 MiB. These are local measurements, not Linux CI
benchmarks; initial network/database population depends on runner connectivity.
