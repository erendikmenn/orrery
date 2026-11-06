#!/usr/bin/env bash
# The gate for a merge result, run before it lands: what `just check` skips for
# speed and CI only sees after the push. The campaign merges of wave 1 went red
# on exactly these: a test target that no longer compiled, an unused import,
# a clippy lint in a test, and an ignored integration test.
#
# Usage: scripts/merge-gate.sh [base]   (default: HEAD^1, the first parent)
#
# It lints and unit-tests the whole workspace at HEAD, and runs the ignored
# integration tests of the crates that changed since `base`, against the
# containers of deploy/docker-compose.yml (scripts/test-integration.sh). It
# changes nothing and needs a clean tree: a dirty one would not be the merge.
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

packages=()
while read -r crate; do
  [[ -n "${crate}" ]] && packages+=("-p" "${crate}")
done < <(sed -n 's|^crates/\([^/]*\)/.*|\1|p' <<<"${changed}" | sort -u)
if ((${#packages[@]} > 0)); then
  echo "==> integration tests: ${packages[*]}"
  ORRERY_TEST_PACKAGES="${packages[*]}" scripts/test-integration.sh
fi
echo "==> the merge gate passed"
