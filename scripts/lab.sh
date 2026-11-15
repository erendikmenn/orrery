#!/usr/bin/env bash
# Isolated local lab. All configuration and reports stay in this worktree.
set -euo pipefail
cd "$(dirname "$0")/.."
set -a
. deploy/.env
set +a
[[ "${COMPOSE_PROJECT_NAME:-}" == orrery-w6 ]] || { echo 'lab requires the isolated orrery-w6 compose project' >&2; exit 1; }
for port in "$ORRERY_CLICKHOUSE_HTTP_PORT" "$ORRERY_CLICKHOUSE_NATIVE_PORT" "$ORRERY_POSTGRES_PORT" "$ORRERY_S3_PORT" "$ORRERY_E2E_PORT" "$ORRERY_E2E_GRPC_PORT" "${ORRERY_LAB_PROVIDER_PORT:-24600}"; do
  [[ "$port" =~ ^24[0-9]{3}$ ]] || { echo 'lab ports must be in 24000-24999' >&2; exit 1; }
done
mkdir -p target/lab
server_pid=''
awake_pid=''
cleanup() {
  if [[ -n "$server_pid" ]]; then kill "$server_pid" 2>/dev/null || true; wait "$server_pid" 2>/dev/null || true; fi
  if [[ -n "$awake_pid" ]]; then kill "$awake_pid" 2>/dev/null || true; wait "$awake_pid" 2>/dev/null || true; fi
  docker compose -p orrery-w6 -f deploy/docker-compose.yml down -v
}
trap cleanup EXIT
if command -v caffeinate >/dev/null; then caffeinate -i -w $$ & awake_pid=$!; fi
docker compose -p orrery-w6 -f deploy/docker-compose.yml up -d --wait
cargo build --locked -p orrery-server
# Where the kernel cannot isolate a code evaluator's network, the weaker sandbox (ADR 0043).
ORRERY_WORKER_COMMAND='exec uv run --directory python --locked --quiet orrery-worker' \
  ORRERY_WORKER_ALLOW_WEAK_CODE_SANDBOX=true \
  target/debug/orrery --role all --listen "127.0.0.1:$ORRERY_E2E_PORT" --otlp-grpc-listen "127.0.0.1:$ORRERY_E2E_GRPC_PORT" > target/lab/server.log 2>&1 &
server_pid=$!
export ORRERY_E2E_ENDPOINT="http://127.0.0.1:$ORRERY_E2E_PORT"
export ORRERY_LAB_SERVER_PID="$server_pid"
export ORRERY_LAB_SERVER_LOG="$PWD/target/lab/server.log"
for _ in $(seq 1 100); do
  if curl -fsS "$ORRERY_E2E_ENDPOINT/readyz" >/dev/null 2>&1; then break; fi
  kill -0 "$server_pid"
  sleep 0.2
done
export PYTHONPATH="$PWD/python/lab:$PWD/python/e2e/src"
uv run --directory python --locked python -m orrery_lab.runner "$@"
