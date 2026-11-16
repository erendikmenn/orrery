#!/usr/bin/env bash
# Runs the UI in a real browser against a real orrery: `just ui-e2e`.
#
# Starts its own compose project (ORRERY_UI_E2E_PROJECT, default orrery-uiw, on its
# lane of deploy/ports.toml or ORRERY_UI_E2E_BASE_PORT), builds the UI and the release binary, which embeds it, and
# starts two processes on the same stores: one in local mode and one with API keys
# (--auth api-key), as scripts/e2e.sh does. The tests send runs through the LangSmith
# SDK and drive headless Chromium: every js/e2e/tests/ui_browser*.test.mjs, one file at a
# time, on the same stack. Everything it started, the containers and their volumes
# included, is gone when it exits.
#
# Needs Chromium. ORRERY_UI_E2E_CHROMIUM names the executable; without it, the headless
# shell of the pinned playwright-core is downloaded once into target/ui-browser/browsers.
# Shared libraries the machine lacks can be unpacked under target/ui-browser/libs (as
# `apt-get download` and `dpkg -x` give them without root); they are put on
# LD_LIBRARY_PATH. No model is called and no key of a provider is read: a test that needs
# a provider serves one itself on loopback, which the local process is allowed to reach
# (ORRERY_LLM_ALLOWED_HOSTS), and its credential is stored under a master key made here.
#
# Only the local-mode process gets a master key, generated here for this run, and may
# reach a provider on 127.0.0.1, so the tests can store a credential and test it against
# a provider of their own; the other process shows what an operator's missing key looks
# like.
#
# The worker token it creates lets a test lease credential checks and end them as a worker
# would, so a job's states can be seen without calling a model. The worker the local process
# supervises (a test of an evaluator or an experiment needs one) runs only the other kinds.
#
# Extra arguments go to `node --test`. Screenshots land in ORRERY_UI_E2E_SHOTS (default
# target/ui-e2e/shots), the logs in target/ui-e2e.
set -euo pipefail

cd "$(dirname "$0")/.."

export COMPOSE_PROJECT_NAME="${ORRERY_UI_E2E_PROJECT:-orrery-uiw}"
# The project's lane in the one port table; ORRERY_UI_E2E_BASE_PORT overrides it.
lane_base() {
  python3 -c 'import sys, tomllib
print(tomllib.load(open("deploy/ports.toml", "rb"))["lanes"][sys.argv[1]]["ports"][0])' "$1"
}
base="${ORRERY_UI_E2E_BASE_PORT:-$(lane_base "${COMPOSE_PROJECT_NAME}")}"
export ORRERY_CLICKHOUSE_HTTP_PORT="$((base + 123))"
export ORRERY_CLICKHOUSE_NATIVE_PORT="$((base + 900))"
export ORRERY_POSTGRES_PORT="$((base + 432))"
export ORRERY_S3_PORT="$((base + 333))"
port="$((base + 484))"
auth_port="$((base + 485))"
grpc_port="$((base + 317))"
auth_grpc_port="$((base + 318))"

work="${PWD}/target/ui-e2e"
compose=(docker compose -p "${COMPOSE_PROJECT_NAME}" -f deploy/docker-compose.yml)

export ORRERY_CLICKHOUSE_URL="http://127.0.0.1:${ORRERY_CLICKHOUSE_HTTP_PORT}"
export ORRERY_CLICKHOUSE_USER=orrery ORRERY_CLICKHOUSE_PASSWORD=orrery-dev
export ORRERY_DATABASE_URL="postgres://orrery:orrery-dev@127.0.0.1:${ORRERY_POSTGRES_PORT}/orrery"
export ORRERY_BLOB_URL="file://${work}/blobs"

local_pid=""
auth_pid=""
stop() {
  for pid in "${local_pid}" "${auth_pid}"; do
    if [[ -n "${pid}" ]]; then
      kill "${pid}" 2>/dev/null || true
      wait "${pid}" 2>/dev/null || true
    fi
  done
  "${compose[@]}" down -v --remove-orphans >/dev/null 2>&1 || true
}
trap stop EXIT

rm -rf "${work}"
mkdir -p "${work}"

pnpm --dir ui install --frozen-lockfile --silent
pnpm --dir ui build
test -f ui/dist/index.html
cargo build --release --locked -p orrery-server
pnpm --dir js/e2e install --frozen-lockfile --silent

if [[ -z "${ORRERY_UI_E2E_CHROMIUM:-}" ]]; then
  export PLAYWRIGHT_BROWSERS_PATH="${PWD}/target/ui-browser/browsers"
  pnpm --dir js/e2e exec playwright-core install chromium-headless-shell
fi
for libs in target/ui-browser/libs/usr/lib/*-linux-gnu; do
  if [[ -d "${libs}" ]]; then
    export LD_LIBRARY_PATH="${PWD}/${libs}${LD_LIBRARY_PATH:+:${LD_LIBRARY_PATH}}"
  fi
done

"${compose[@]}" up -d --wait

orrery="${PWD}/target/release/orrery"
master_key="$(head -c 32 /dev/urandom | base64)"
# A code evaluator's test needs a worker, and the tests of a queued job need one not to
# take credential checks: the supervised worker runs every other kind, which is what
# `just run` starts minus the kind the tests play the worker for. Where the kernel cannot
# isolate a code evaluator's network, it runs the weaker sandbox (ADR 0043).
# A root-only list takes a run whose parent never arrived two seconds after its trace went
# quiet, so the browser test of that marker need not wait the default two minutes.
ORRERY_MASTER_KEY="${master_key}" ORRERY_LLM_ALLOWED_HOSTS=127.0.0.1 \
  ORRERY_PARENT_SETTLE_SECONDS=2 \
  ORRERY_WORKER_KINDS=evaluate_run,run_experiment_target \
  ORRERY_WORKER_ALLOW_WEAK_CODE_SANDBOX=true \
  ORRERY_WORKER_COMMAND="exec uv run --directory python --locked --quiet orrery-worker" \
  "${orrery}" --role all --listen "127.0.0.1:${port}" \
  --otlp-grpc-listen "127.0.0.1:${grpc_port}" >"${work}/orrery.log" 2>&1 &
local_pid=$!

wait_healthy() {
  local url="$1" pid="$2" log="$3"
  for _ in $(seq 1 300); do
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
wait_healthy "http://127.0.0.1:${port}" "${local_pid}" "${work}/orrery.log"

json_field() {
  python3 -c "import json, sys; print(json.load(sys.stdin)['$1'])"
}
workspace_id="$("${orrery}" admin create-workspace --name "ui-e2e-second" \
  2>>"${work}/orrery-auth.log" | json_field id)"
api_key="$("${orrery}" admin create-api-key --workspace "${workspace_id}" \
  --name ui-e2e 2>>"${work}/orrery-auth.log" | json_field key)"
worker_token="$("${orrery}" admin create-worker-token --name ui-e2e \
  2>>"${work}/orrery-auth.log" | json_field token)"
"${orrery}" --role all --auth api-key --migrate false \
  --listen "127.0.0.1:${auth_port}" \
  --otlp-grpc-listen "127.0.0.1:${auth_grpc_port}" >>"${work}/orrery-auth.log" 2>&1 &
auth_pid=$!
wait_healthy "http://127.0.0.1:${auth_port}" "${auth_pid}" "${work}/orrery-auth.log"

export ORRERY_UI_E2E_ENDPOINT="http://127.0.0.1:${port}"
export ORRERY_UI_E2E_AUTH_ENDPOINT="http://127.0.0.1:${auth_port}"
export ORRERY_UI_E2E_API_KEY="${api_key}"
export ORRERY_UI_E2E_WORKER_TOKEN="${worker_token}"
export ORRERY_UI_E2E_SHOTS="${ORRERY_UI_E2E_SHOTS:-${work}/shots}"

cd js/e2e
node --disable-warning=LANGSMITH_DEPRECATED_READ_RUN --import ./tests/clean-env.mjs \
  --test --test-concurrency=1 "$@" tests/ui_browser*.test.mjs
