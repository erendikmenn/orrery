#!/usr/bin/env bash
# Runs the end-to-end test suite against a freshly built orrery.
#
# Starts the local databases (deploy/docker-compose.yml, left running), builds
# and starts `orrery --role all` on dedicated ports (HTTP and OTLP/gRPC) with
# the eval worker of python/worker under its supervision (ADR 0015; the
# worker logs into the same file, and leases jobs for 10 s, so a job whose
# worker was killed is requeued within seconds), waits for /healthz, runs
# the pytest tests
# marked `e2e` (extra arguments are passed to pytest), then the JS SDK tests
# in js/e2e.
#
# A second orrery on the same stores requires API keys (`--auth api-key`),
# for the tests that need authentication on: it gets a fresh workspace and
# key from `orrery admin`, and a URL signing key generated here, which the
# tests use to mint an expired attachment URL.
#
# Both processes get the same master key (ORRERY_MASTER_KEY), generated
# here for this run, so the first one's proxy decrypts the provider
# credentials stored through the second; the tests store them in the fresh
# workspace only, whose data keys are shredded when the suite ends.
#
# LLM tests use the shared OpenAI / Anthropic / OpenRouter fixture and skip
# cleanly when all eligible keys are missing or exhausted (ADR 0008).
#
# Like scripts/test-integration.sh, it reads deploy/.env when present, so
# changed compose ports and passwords reach the containers, orrery and the
# tests alike.
set -euo pipefail

cd "$(dirname "$0")/.."

if [[ -f deploy/.env ]]; then
  set -a
  # shellcheck disable=SC1091
  . deploy/.env
  set +a
fi

port="${ORRERY_E2E_PORT:-18484}"
grpc_port="${ORRERY_E2E_GRPC_PORT:-14317}"
endpoint="http://127.0.0.1:${port}"
grpc_endpoint="127.0.0.1:${grpc_port}"
auth_port="${ORRERY_E2E_AUTH_PORT:-18485}"
auth_grpc_port="${ORRERY_E2E_AUTH_GRPC_PORT:-14318}"
auth_endpoint="http://127.0.0.1:${auth_port}"
log_dir="target/e2e"
log_file="${log_dir}/orrery.log"
auth_log_file="${log_dir}/orrery-auth.log"

# A worktree's project owns a lane: without its ports in deploy/.env, the defaults above
# would put two worktrees on the same listeners.
python3 scripts/lib/e2e_lane.py "${port}" "${grpc_port}" "${auth_port}" "${auth_grpc_port}"

docker compose -f deploy/docker-compose.yml up -d --wait
cargo build --locked -p orrery-server

mkdir -p "${log_dir}"
master_key="$(head -c 32 /dev/urandom | base64)"
# The real-traffic corpus replays runs at the times they were recorded, however long ago.
# Where the kernel cannot isolate a code evaluator's network (macOS, Linux before 6.7),
# the worker runs the weaker sandbox instead of refusing code evaluators; a kernel that
# can isolate it still does (ADR 0043), and the network case skips elsewhere.
ORRERY_MASTER_KEY="${master_key}" \
  ORRERY_WORKER_COMMAND="exec uv run --directory python --locked --quiet orrery-worker" \
  ORRERY_WORKER_ALLOW_WEAK_CODE_SANDBOX=true \
  ORRERY_WORKER_LEASE_SECONDS=10 \
  ORRERY_INGEST_MAX_START_AGE_DAYS=36500 \
  ./target/debug/orrery --role all --listen "127.0.0.1:${port}" \
  --otlp-grpc-listen "${grpc_endpoint}" >"${log_file}" 2>&1 &
orrery_pid=$!
auth_pid=""
workspace_id=""
stop() {
  for pid in "${orrery_pid}" "${auth_pid}"; do
    if [[ -n "${pid}" ]]; then
      kill "${pid}" 2>/dev/null || true
      wait "${pid}" 2>/dev/null || true
    fi
  done
  # The run's master key is gone with it: destroy the data keys it wrapped.
  if [[ -n "${workspace_id}" ]]; then
    ./target/debug/orrery admin shred-workspace-keys --workspace "${workspace_id}" \
      >/dev/null 2>>"${auth_log_file}" || true
  fi
}
trap stop EXIT

# Waits for /healthz of the process `pid` at `url`, else prints `log`.
wait_healthy() {
  local url="$1" pid="$2" log="$3"
  for _ in $(seq 1 100); do
    if curl -fsS "${url}/healthz" >/dev/null 2>&1; then
      return 0
    fi
    if ! kill -0 "${pid}" 2>/dev/null; then
      break
    fi
    sleep 0.1
  done
  echo "orrery did not become healthy at ${url}; log follows:" >&2
  cat "${log}" >&2
  exit 1
}
wait_healthy "${endpoint}" "${orrery_pid}" "${log_file}"

# The authenticated process: a fresh workspace of the default organization
# (which the first process created) and a key of it.
json_field() {
  python3 -c "import json, sys; print(json.load(sys.stdin)['$1'])"
}
workspace_id="$(./target/debug/orrery admin create-workspace \
  --name "e2e-auth-$(date +%s)-$$" 2>>"${auth_log_file}" | json_field id)"
api_key="$(./target/debug/orrery admin create-api-key --workspace "${workspace_id}" \
  --name e2e 2>>"${auth_log_file}" | json_field key)"
signing_key="$(head -c 32 /dev/urandom | base64)"
ORRERY_URL_SIGNING_KEY="${signing_key}" ORRERY_MASTER_KEY="${master_key}" \
  ./target/debug/orrery --role all --auth api-key \
  --migrate false --listen "127.0.0.1:${auth_port}" \
  --otlp-grpc-listen "127.0.0.1:${auth_grpc_port}" >>"${auth_log_file}" 2>&1 &
auth_pid=$!
wait_healthy "${auth_endpoint}" "${auth_pid}" "${auth_log_file}"
export ORRERY_E2E_AUTH_ENDPOINT="${auth_endpoint}"
export ORRERY_E2E_API_KEY="${api_key}"
export ORRERY_E2E_URL_SIGNING_KEY="${signing_key}"
export ORRERY_E2E_LOGS="${PWD}/${log_file}:${PWD}/${auth_log_file}"

ORRERY_E2E_ENDPOINT="${endpoint}" ORRERY_E2E_OTLP_GRPC_ENDPOINT="${grpc_endpoint}" \
  uv run --directory python --locked pytest -m e2e "$@"

pnpm --dir js/e2e install --frozen-lockfile --silent
ORRERY_E2E_ENDPOINT="${endpoint}" pnpm --dir js/e2e test
