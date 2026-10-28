#!/usr/bin/env bash
# Runs the end-to-end test suite against a freshly built orrery.
#
# Starts the local databases (deploy/docker-compose.yml, left running), builds
# and starts `orrery --role all` on dedicated ports (HTTP and OTLP/gRPC),
# waits for /healthz, runs the pytest tests marked `e2e` (extra arguments are
# passed to pytest), then the JS SDK tests in js/e2e.
#
# Tests that call an LLM read OPENROUTER_API_KEY from the environment and skip
# cleanly when it is not set.
set -euo pipefail

cd "$(dirname "$0")/.."

port="${ORRERY_E2E_PORT:-18484}"
grpc_port="${ORRERY_E2E_GRPC_PORT:-14317}"
endpoint="http://127.0.0.1:${port}"
grpc_endpoint="127.0.0.1:${grpc_port}"
log_dir="target/e2e"
log_file="${log_dir}/orrery.log"

docker compose -f deploy/docker-compose.yml up -d --wait
cargo build --locked -p orrery-server

mkdir -p "${log_dir}"
./target/debug/orrery --role all --listen "127.0.0.1:${port}" \
  --otlp-grpc-listen "${grpc_endpoint}" >"${log_file}" 2>&1 &
orrery_pid=$!
trap 'kill "${orrery_pid}" 2>/dev/null || true; wait "${orrery_pid}" 2>/dev/null || true' EXIT

healthy=false
for _ in $(seq 1 100); do
  if curl -fsS "${endpoint}/healthz" >/dev/null 2>&1; then
    healthy=true
    break
  fi
  if ! kill -0 "${orrery_pid}" 2>/dev/null; then
    break
  fi
  sleep 0.1
done
if [[ "${healthy}" != true ]]; then
  echo "orrery did not become healthy at ${endpoint}; log follows:" >&2
  cat "${log_file}" >&2
  exit 1
fi

ORRERY_E2E_ENDPOINT="${endpoint}" ORRERY_E2E_OTLP_GRPC_ENDPOINT="${grpc_endpoint}" \
  uv run --directory python --locked pytest -m e2e "$@"

pnpm --dir js/e2e install --frozen-lockfile --silent
ORRERY_E2E_ENDPOINT="${endpoint}" pnpm --dir js/e2e test
