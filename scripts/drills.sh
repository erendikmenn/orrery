#!/usr/bin/env bash
# Upgrade and restore drills with real binaries (RB 5.1 U-01..U-11, 5.2 B-01..B-09).
#
# usage: scripts/drills.sh <drill> [--previous <earlier main commit>] [--out <dir>] ...
#
# N is this tree's target/debug/orrery (built first); N-1 is built from `--previous`
# with git archive into target/compat/<sha>, so no branch or worktree is touched.
# The drills run on the compose project and ports deploy/.env names (a worktree lane
# of deploy/ports.toml), in databases of their own; the restore drills recreate
# that project's containers and volumes. No provider key reaches any process.
# `python -m tools.drills --help` lists the drills and options.
set -euo pipefail
cd "$(dirname "$0")/.."
[[ -f deploy/.env ]] || { echo "drills: deploy/.env must name this worktree's lane" >&2; exit 2; }
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
cargo build --locked -p orrery-server
cargo build --manifest-path harness/Cargo.toml --locked -p orrery-loadgen --target-dir target
exec env -u OPENAI_API_KEY -u ANTHROPIC_API_KEY -u OPENROUTER_API_KEY \
  uv run --directory python --locked python -m tools.drills "$@"
