#!/usr/bin/env bash
# Runs every check CI runs that needs no containers. `just check` calls this
# script, and so does CI, so the two cannot drift apart.
#
# Usage: scripts/check.sh [install|lint|test|build|all]   (default: all)
set -euo pipefail

cd "$(dirname "$0")/.."

step() {
  printf '\n==> %s\n' "$*"
}

require() {
  for tool in "$@"; do
    if ! command -v "${tool}" >/dev/null 2>&1; then
      echo "error: '${tool}' is required but was not found on PATH" >&2
      exit 1
    fi
  done
}

install_deps() {
  require uv pnpm
  step "python: uv sync"
  uv sync --directory python --locked
  step "lab: isolated test dependencies"
  uv sync --project python/lab --locked --group test
  uv sync --project python/lab/envs/crewai --locked --group test
  uv sync --project python/lab/envs/pydantic-ai --locked --group test
  pnpm --dir js/lab install --frozen-lockfile
  step "ui: pnpm install"
  pnpm --dir ui install --frozen-lockfile
  step "js e2e: pnpm install"
  pnpm --dir js/e2e install --frozen-lockfile
}

lint() {
  require cargo uv pnpm
  step "security: pinned actionlint and zizmor"
  uv run --directory python --locked python tools/security_tools.py workflows
  step "security: forbidden dependency guard"
  uv run --directory python --locked python tools/check_dependencies.py
  step "rust: cargo fmt --check"
  cargo fmt --all --check
  step "rust: cargo clippy"
  cargo clippy --workspace --all-targets --locked -- -D warnings
  step "rust: the binary keeps serde_json's default float parsing"
  binary_features="$(cargo tree -p orrery-server --locked -e features,normal --target all)"
  if [[ "${binary_features}" == *'"float_roundtrip"'* ]]; then
    echo "error: the binary now has serde_json's float_roundtrip, which changes mapping-1 replay" >&2
    exit 1
  fi
  step "harness: cargo fmt --check"
  cargo fmt --manifest-path harness/Cargo.toml --all --check
  step "harness: cargo clippy"
  cargo clippy --manifest-path harness/Cargo.toml --workspace --all-targets --locked \
    --target-dir "${CARGO_TARGET_DIR:-target}" -- -D warnings
  step "fuzz: cargo fmt --check"
  cargo fmt --manifest-path fuzz/Cargo.toml --all --check
  step "python: ruff check"
  uv run --directory python --locked ruff check
  step "python: ruff format --check"
  uv run --directory python --locked ruff format --check
  step "python: mypy"
  uv run --directory python --locked mypy
  step "lab: mypy (framework packages are isolated from the worker environment)"
  uv run --directory python --locked mypy --ignore-missing-imports \
    --disable-error-code untyped-decorator lab/orrery_lab
  step "ui: lint"
  pnpm --dir ui lint
  step "ui: typecheck"
  pnpm --dir ui typecheck
  step "ui: generated API types match api/openapi.yaml"
  pnpm --dir ui api:check
  step "api: OpenAPI lint"
  uv run --directory python --locked python tools/lint_openapi.py ../api/openapi.yaml
  step "tests: campaign registry"
  uv run --directory python --locked python -m tools.registry report
  step "tests: mutation groups"
  uv run --directory python --locked python tools/mutants.py validate
  step "deps: license policy (ADR 0009, ADR 0011, ADR 0020, ADR 0032)"
  uv run --directory python --locked python tools/check_licenses.py ..
  step "deps: reviewed lab exclusions (ADR 0020)"
  uv run --directory python --locked python tools/check_lab_exclusions.py ..
  step "deps: RustSec/bans and OSV lockfile gates; pnpm advisory reports"
  uv run --directory python --locked python tools/audit_dependencies.py
}

unit_tests() {
  require cargo uv pnpm
  step "rust: cargo test"
  cargo test --workspace --locked
  # jsonschema, a dev-dependency of orrery-api, turns on serde_json's
  # float_roundtrip in every workspace test build. The binary has it off, so
  # only this crate alone reads floats as the binary does.
  step "rust: orrery-core alone, with the binary's float parsing"
  ORRERY_TEST_SHIPPED_FLOATS=1 cargo test -p orrery-core --lib --locked
  step "harness: cargo test"
  cargo test --manifest-path harness/Cargo.toml --workspace --locked \
    --target-dir "${CARGO_TARGET_DIR:-target}"
  step "fuzz: replay the committed corpora through the targets' oracles"
  scripts/fuzz.sh --replay
  step "scripts: campaign guard"
  python3 -m unittest discover -s scripts/lib -p 'test_*.py'
  step "python: pytest"
  uv run --directory python --locked pytest
  step "lab: dependency interoperability and JS observer tests"
  uv run --project python/lab/envs/pydantic-ai --locked --group test \
    python python/lab/checks/usage.py
  node --test js/lab/tests/*.test.mjs
  step "oracle live: harness tests (a standalone uv project, outside python's testpaths)"
  uv run --project python/oracle/live --locked pytest python/oracle/live/tests
  step "ui: vitest"
  pnpm --dir ui test --run
}

build() {
  require cargo pnpm
  step "rust: cargo build"
  cargo build --workspace --locked
  step "ui: vite build"
  pnpm --dir ui build
}

case "${1:-all}" in
  install) install_deps ;;
  lint) lint ;;
  test) unit_tests ;;
  build) build ;;
  all)
    install_deps
    lint
    unit_tests
    build
    printf '\nAll checks passed.\n'
    ;;
  *)
    echo "usage: $0 [install|lint|test|build|all]" >&2
    exit 2
    ;;
esac
