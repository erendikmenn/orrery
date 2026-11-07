#!/usr/bin/env bash
# The gate for a merge result, run before it lands: what `just check` skips for
# speed and CI only sees after the push. The campaign merges of wave 1 went red
# on exactly these: a test target that no longer compiled, an unused import,
# a clippy lint in a test, and an ignored integration test.
#
# Usage: scripts/merge-gate.sh [base]   (default: HEAD^1, the first parent)
#
# It lints and unit-tests the whole workspace at HEAD, compares what the four
# test runners discover with the registry's records, and runs the ignored
# integration tests of the crates that changed since `base`, against the
# containers of deploy/docker-compose.yml (scripts/test-integration.sh). It
# changes nothing but ignored files and needs a clean tree: a dirty one would
# not be the merge.
set -euo pipefail

cd "$(dirname "$0")/.."

base="${1:-HEAD^1}"
if [[ -n "$(git status --porcelain)" ]]; then
  echo "error: the tree is not clean, so this would not test the merge" >&2
  exit 1
fi
changed="$(git diff --name-only "${base}" HEAD)"

echo "==> rust: fmt, clippy --all-targets, unit tests"
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --lib --bins --locked

if grep -q '^python/' <<<"${changed}"; then
  echo "==> python: ruff, mypy"
  uv run --directory python --locked ruff check
  uv run --directory python --locked ruff format --check
  uv run --directory python --locked mypy
fi

# Discovery runs always: a contract edit changes case IDs with no test file changed.
echo "==> registry: runner discovery against the reviewed records"
lists=target/merge-gate
mkdir -p "${lists}"
pnpm --dir ui install --frozen-lockfile --silent
pnpm --dir js/e2e install --frozen-lockfile --silent
cargo test --workspace --locked -- --list >"${lists}/cargo.txt" 2>&1 || {
  cat "${lists}/cargo.txt" >&2
  exit 1
}
uv run --directory python --locked pytest --collect-only -q \
  -o addopts='--import-mode=importlib --strict-markers' >"${lists}/pytest.txt" 2>&1 || {
  cat "${lists}/pytest.txt" >&2
  exit 1
}
node --disable-warning=LANGSMITH_DEPRECATED_READ_RUN --test --test-name-pattern='^$' \
  --test-reporter=tap js/e2e/tests/*.test.mjs >"${lists}/node.txt" 2>&1 || {
  cat "${lists}/node.txt" >&2
  exit 1
}
pnpm --dir ui exec vitest list --json >"${lists}/vitest.json"
uv run --directory python --locked python -m tools.registry verify-discovery \
  --cargo-list "../${lists}/cargo.txt" \
  --pytest-list "../${lists}/pytest.txt" \
  --node-list "../${lists}/node.txt" \
  --vitest-list "../${lists}/vitest.json"

packages=()
while read -r crate; do
  [[ -n "${crate}" ]] && packages+=("-p" "${crate}")
done < <(sed -n 's|^crates/\([^/]*\)/.*|\1|p' <<<"${changed}" | sort -u)
if ((${#packages[@]} > 0)); then
  echo "==> integration tests: ${packages[*]}"
  ORRERY_TEST_PACKAGES="${packages[*]}" scripts/test-integration.sh
fi
echo "==> the merge gate passed"
