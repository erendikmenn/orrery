#!/usr/bin/env bash
# Real CLI traffic through an isolated stack: compose project orrery-w8, ports
# 49000-49999, removed on exit. Arguments go to orrery-reality; the default is
# the pilot. Models are reached only through the CLIs, and every run is counted
# in target/real-llm/budget.jsonl before it starts.
set -euo pipefail
cd "$(dirname "$0")/.."

reality=(uv run --directory python --locked orrery-reality)
awake_pid=''
cleanup() {
  "${reality[@]}" down
  if [[ -n "$awake_pid" ]]; then kill "$awake_pid" 2>/dev/null || true; wait "$awake_pid" 2>/dev/null || true; fi
}
if command -v caffeinate >/dev/null; then caffeinate -i -w $$ & awake_pid=$!; fi
cargo build --locked -p orrery-server
trap cleanup EXIT
"${reality[@]}" up
"${reality[@]}" "${@:-pilot}"
