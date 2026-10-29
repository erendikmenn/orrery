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
