# orrery task runner. Run `just` to list the recipes.

set shell := ["bash", "-euo", "pipefail", "-c"]

compose := "docker compose -f deploy/docker-compose.yml"

# List the available recipes
default:
    @just --list --unsorted

# Install Python and UI dependencies from the lockfiles
install:
    scripts/check.sh install

# Start local ClickHouse, Postgres and S3 (SeaweedFS) and wait until they are healthy
dev-up:
    {{ compose }} up -d --wait

# Stop the local databases (data volumes are kept)
dev-down:
    {{ compose }} down

# Stop the local databases and delete their data volumes
dev-reset:
    {{ compose }} down -v

# Format Rust, Python and UI code in place
fmt:
    cargo fmt --all
    uv run --directory python --locked ruff check --select I --fix
    uv run --directory python --locked ruff format
    pnpm --dir ui format

# Run all linters and type checkers
lint:
    scripts/check.sh lint

# Validate the campaign registry and generate target/registry coverage artifacts
registry:
    uv run --directory python --locked python -m tools.registry report

# Run unit tests (no containers needed)
test:
    scripts/check.sh test

# Run integration tests against real ClickHouse, Postgres and S3 containers
test-integration *args:
    scripts/test-integration.sh {{ args }}

# Gate a merge result before it lands (args: the base, default the first parent)
merge-gate *args:
    scripts/merge-gate.sh {{ args }}

# Run end-to-end tests against a freshly started orrery (args go to pytest)
e2e *args:
    scripts/e2e.sh {{ args }}

# Drive the UI in headless Chromium against the release binary on its own stack (args go to node --test)
ui-e2e *args:
    scripts/ui-e2e.sh {{ args }}

# Build the orrery binary and the UI bundle
build:
    scripts/check.sh build

# Build the release binary with the UI embedded; stops if the UI did not build
release:
    pnpm --dir ui install --frozen-lockfile
    pnpm --dir ui build
    test -f ui/dist/index.html
    cargo build --release --locked -p orrery-server

# Run everything CI runs without containers (same as scripts/check.sh)
check:
    scripts/check.sh

# Scan the source tree and full Git history with the pinned gitleaks CLI, then this machine's real run ids
secrets:
    uv run --directory python --locked python tools/check_secrets.py
    uv run --directory python --locked orrery-reality leak-scan

# Gate Rust bans and OSV lockfile vulnerabilities; report pnpm advisories
audit:
    uv run --directory python --locked python tools/audit_dependencies.py

# Run an isolated split-stack robustness scenario and preserve its manifest
robustness *args:
    scripts/robustness.sh {{ args }}

# Fuzz a target with AFL++ (`just fuzz --list` names them; args: target, seconds)
fuzz *args:
    scripts/fuzz.sh {{ args }}

# Run a mutation group against its threshold (no args: list the groups; `count`: count mutants)
[positional-arguments]
mutants *args:
    scripts/mutants.sh "$@"

# Run a timed framework lab block with its observers (needs deploy/.env for orrery-w6; args go to the runner)
lab *args:
    scripts/lab.sh {{ args }}

# Run real Claude and Codex CLI traffic through an isolated stack (args go to orrery-reality; default is the pilot)
reality *args:
    scripts/reality.sh {{ args }}

# Repeat the CrewAI exclusion gate and offline crew on the latest CrewAI (no model, no key)
crewai-canary:
    scripts/crewai-canary.sh

# Start the UI dev server
ui-dev:
    pnpm --dir ui dev

# Run orrery locally with every role in one process and a supervised eval worker (args go to orrery)
run *args:
    ORRERY_WORKER_COMMAND="${ORRERY_WORKER_COMMAND-exec uv run --directory python --locked --quiet orrery-worker}" \
      cargo run --locked -p orrery-server -- --role all {{ args }}

# Verify documented security controls on an isolated stack (unit/timing/zap/nightly lanes available)
[positional-arguments]
security *args:
    scripts/security.sh "$@"
