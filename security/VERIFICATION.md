# B-3 follow-up verification (2026-10-29)

All commands ran from `/Users/mehmeterendikmen/Projects/orrery-wt/security`.
Live commands used the isolated `deploy/.env`, project `orrery-w4`, and
44000–44999 ports. Direct live invocations below were preceded by
`set -a; . deploy/.env; set +a`. No production behavior was changed.

## Release recursion classification

```sh
CARGO_BUILD_JOBS=2 cargo build --locked --release -p orrery-server
docker build --build-arg CARGO_BUILD_JOBS=2 -f deploy/test/orrery.Dockerfile -t orrery-security-h8:local .
uv run --directory python --locked python -m security.depth_probe macos-release
uv run --directory python --locked python -m security.depth_probe linux-h8
```

Both platforms accepted and read back depth 1,000 and rejected 1,001 with 422.
Neither release aborted. Both were repeated after fresh database isolation
was introduced. The debug macOS failure remains open. See [FINDINGS.md](FINDINGS.md)
for the image identity and repeated fresh-process observations.

## Repository and lane checks

```sh
cargo fmt --all --check
CARGO_BUILD_JOBS=2 cargo clippy --workspace --all-targets -- -D warnings
CARGO_BUILD_JOBS=2 cargo test --workspace
uv run --directory python ruff check
uv run --directory python ruff format --check
uv run --directory python mypy
uv run --directory python pytest security -q
CARGO_BUILD_JOBS=2 just check
CARGO_BUILD_JOBS=2 just security limits -q
bash -n scripts/security.sh
uv run --directory python --locked python tools/security_tools.py workflows
uv run --directory python --locked python -m tools.registry report
uv run --directory python --locked pytest tools/tests/test_registry.py -q
```

Formatting, clippy, ruff, mypy, workflow checks and registry validation passed.
Workspace Rust tests: 526 passed, 298 container/long-running tests ignored.
The security unit invocation: 223 passed, 601 live/optional cases skipped.
`just check` passed all repository checks: 545 Rust/harness tests passed,
601 Python tests passed (602 skipped, 49 e2e deselected), and the UI test and
build passed. Dependency/license/advisory gates passed too.

The limits lane's HTTP phase: **392 passed, 1 skipped, 6 strict expected
failures**, in 1,239.24 seconds. The skip is the fixed 64 MiB page ceiling's
redundant lowered-fixture instance. Expected failures are findings, not
passing controls. The first run also completed 110 Rust tests successfully. It then exited 127
because its shell source had been edited while that process was running; its
EXIT cleanup still removed the isolated volumes. The final committed runner
was rerun unchanged with `just security limits -q -k 'lim008 or lim011'`: this
rechecks its orchestration and all Rust regressions while avoiding repetition
of the already-passing large Python bodies. An earlier retry exposed argument
re-splitting in the just recipe; the dedicated fix preserves quoted arguments
and its quoted unit filter passed (7 passed, 1 skipped). The final result is
recorded below.

The final runner exited **0**: 10 HTTP tests passed, 404 were deliberately
deselected, and one known debug-depth failure xfailed; 622 Rust tests passed
and 10 unrelated container library tests remained ignored. The separately
run query target passed four more tests and was then included in the lane.
The runner removed all of its containers and volumes on exit.

## Supplemental final boundary checks

These targeted invocations verified additions made while the longer lane
was already running; each passed after fixture corrections. They avoid
repeating unrelated heavy requests. Rust commands used `CARGO_BUILD_JOBS=2`.

```sh
uv run --directory python pytest security/test_limit_timeouts.py --security-live --security-heavy -q --tb=short
uv run --directory python pytest security/test_limit_ingest.py -k 'lim008 and examples' --security-live --security-heavy -q --tb=short
uv run --directory python pytest security/test_limit_payloads.py -k 'lim018 or comparison' --security-live -q --tb=short
cargo test --locked -p orrery-ingest --test langsmith lim021 -- --ignored --nocapture
cargo test --locked -p orrery-ingest --test langsmith lim02 -- --ignored --test-threads=2
cargo test --locked -p orrery-queue --test security_limits lim041_throttled -- --ignored
cargo test --locked -p orrery-storage --test security_limits lim023 -- --ignored --test-threads=3 --nocapture
cargo test --locked -p orrery-storage --test security_limits lim023_byte -- --ignored
cargo test --locked -p orrery-blob --test security_limits lim020_four
cargo test --locked -p orrery-server --lib lim041_050
cargo test --offline -p orrery-eval --test scheduler lim043_ -- --include-ignored --test-threads=2
cargo test --locked -p orrery-eval --test scheduler lim043_running -- --ignored
cargo test --offline -p orrery-api --test experiments lim051 -- --ignored
cargo test --locked -p orrery-api --test experiments -p orrery-storage --test feedback -- --ignored --test-threads=2
cargo test --locked -p orrery-storage --test query -- --ignored --test-threads=2
cargo test --locked -p orrery-llm --test client -- --include-ignored --test-threads=2
```

Concurrent supplemental HTTP invocations used their own explicitly exported
ports: 44554/44555 HTTP and 44387/44388 gRPC; fixtures apply their documented
additional offset where needed. The wire-deadline fixture owns offset +60.

The first combined `lim02` run exposed a randomized cache-eviction fixture:
a random UUID distribution did not guarantee eviction in every shard. Balanced
UUID suffixes fixed that fixture; the targeted eviction rerun and the full
limits lane passed. Its 60-second deferral test passed on the original run.
Other development-only fixture corrections included nullable ClickHouse
length readback and warming serialized schema lookup before measuring insert
concurrency. No product fix was made to make those checks pass.

The initial repository Python check found stale test-catalog hashes. The
refresh commit preserves existing assertion mappings, records 55 new Rust
cases without claiming acceptance coverage, and restores the full gate.
Intermediate test commits therefore need that later catalog-refresh commit
for whole-repository registry validation; history was not rewritten.

[The LIM inventory](LIMITS.md) distinguishes exact boundaries, adjacent
representable values, lowered settings and remaining resource-fault gaps.
Quiet-window evidence and new findings are recorded in [FINDINGS.md](FINDINGS.md).


## Quiet-window decision and cleanup

With our builds and tests stopped, three samples at 19:14:50, 19:17:07 and
19:17:54 UTC showed one-minute loads 7.33, 6.55 and 9.05. Other Compose
projects exceeded 5% CPU (up to 91.95%); the latter samples also had other
builds running. AC power was present. No valid comparison was run. These
measurements predate restarting the final orchestration check.

The final cleanup completed successfully:

```sh
docker compose -p orrery-w4 -f deploy/docker-compose.yml down -v
git status --short
```

No worktree test/server executables or `orrery-w4` containers remained.
The final `just check` passed again after the runner updates.

Remaining verification gaps are explicit in LIM-046/048 of [LIMITS.md](LIMITS.md).
New findings B3-F005–007 need coordinator decisions; existing findings are
unchanged. Registry clause mappings for new Rust cases remain pending and
therefore do not inflate the acceptance-coverage report.


The four-runner discovery audit also passed: cargo=824, pytest=428, node=12,
vitest=1. The Python security directory is independently collected by pytest;
the registry's historical package filter excludes it.


Discovery commands (all passed; collection does not run external providers):

```sh
CARGO_BUILD_JOBS=2 cargo test --workspace --locked -- --list > target/security/registry-cargo-list.txt 2>&1
uv run --directory python --locked pytest --collect-only -q -o addopts='--import-mode=importlib --strict-markers' > target/security/registry-pytest-list.txt 2>&1
node --disable-warning=LANGSMITH_DEPRECATED_READ_RUN --test --test-name-pattern='^$' --test-reporter=tap js/e2e/tests/*.test.mjs > target/security/registry-node-list.txt 2>&1
pnpm --dir ui exec vitest list --json > target/security/registry-vitest-list.json
uv run --directory python --locked python -m tools.registry verify-discovery --cargo-list ../target/security/registry-cargo-list.txt --pytest-list ../target/security/registry-pytest-list.txt --node-list ../target/security/registry-node-list.txt --vitest-list ../target/security/registry-vitest-list.json
```
