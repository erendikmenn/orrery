#!/usr/bin/env bash
# The compat matrix (RB 6, RC-7): every cell of python/compat/matrix.toml runs its
# core suite (python/compat, js/compat) against this tree's orrery.
#
# usage: scripts/compat.sh [--only <cell id prefix> ...] [--out <dir>] [--parallel <n>]
#
# Cells install into target/compat/envs (uv venvs with their own Python under
# target/compat/python, pnpm installs with their own Node under target/compat/fnm);
# nothing is added to a lockfile of the repository. orrery runs in local mode on
# the compose project and ports of deploy/.env. No provider key reaches any cell.
set -euo pipefail
cd "$(dirname "$0")/.."
[[ -f deploy/.env ]] || { echo "compat: deploy/.env must name this worktree's lane" >&2; exit 2; }
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
cargo build --locked -p orrery-server
exec env -u OPENAI_API_KEY -u ANTHROPIC_API_KEY -u OPENROUTER_API_KEY \
  uv run --directory python --locked python -m tools.drills.compat "$@"
