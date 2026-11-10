#!/usr/bin/env bash
# The N-1 drill of ADR 0034: a built previous orrery replays an archive this
# build wrote, skips the records of mapping rules it does not know (an OTLP
# span with a redacted key is version 6) and does not abort.
#
# usage: scripts/n1-replay-drill.sh <previous orrery binary>
#
# The previous binary comes from a checkout of the release before the one
# under test (`git worktree add ... <rev>`, `cargo build -p orrery-server`).
# Run it against the local databases (`just dev-up`) from a build of this tree
# (target/debug/orrery); it makes a database of its own in each and drops them
# at the end. ORRERY_N1_PORT and ORRERY_N1_GRPC_PORT choose where this build
# listens while it writes the archive.
set -euo pipefail

cd "$(dirname "$0")/.."

previous="${1:?usage: scripts/n1-replay-drill.sh <previous orrery binary>}"
[[ -x "${previous}" ]] || { echo "not executable: ${previous}" >&2; exit 2; }
current=./target/debug/orrery
[[ -x "${current}" ]] || { echo "build this tree first: ${current}" >&2; exit 2; }

set -a
# shellcheck disable=SC1091
. deploy/.env.example
if [[ -f deploy/.env ]]; then
  # shellcheck disable=SC1091
  . deploy/.env
fi
set +a

port="${ORRERY_N1_PORT:-18486}"
grpc_port="${ORRERY_N1_GRPC_PORT:-14319}"
db="orrery_n1_$$"
work="$(mktemp -d "${PWD}/target/n1-drill.XXXXXX")"
blob="${work}/blob"
mkdir -p "${blob}"
compose=(docker compose -f deploy/docker-compose.yml)
server=""

ch() {
  "${compose[@]}" exec -T clickhouse clickhouse-client \
    --user "${ORRERY_CLICKHOUSE_USER}" --password "${ORRERY_CLICKHOUSE_PASSWORD}" \
    --query "$1"
}
pg() {
  "${compose[@]}" exec -T postgres psql -q -At \
    -U "${ORRERY_POSTGRES_USER}" -d "$1" -c "$2"
}
cleanup() {
  if [[ -n "${server}" ]]; then
    kill "${server}" 2>/dev/null || true
    wait "${server}" 2>/dev/null || true
  fi
  ch "DROP DATABASE IF EXISTS ${db}" >/dev/null 2>&1 || true
  ch "DROP DATABASE IF EXISTS ${db}_old" >/dev/null 2>&1 || true
  pg "${ORRERY_POSTGRES_DB}" "DROP DATABASE IF EXISTS ${db}" >/dev/null 2>&1 || true
  rm -rf "${work}"
}
trap cleanup EXIT

pg "${ORRERY_POSTGRES_DB}" "CREATE DATABASE ${db}" >/dev/null
ch "CREATE DATABASE ${db}" >/dev/null
ch "CREATE DATABASE ${db}_old" >/dev/null

export ORRERY_DATABASE_URL="${ORRERY_DATABASE_URL%/*}/${db}"
export ORRERY_CLICKHOUSE_DATABASE="${db}"
export ORRERY_BLOB_URL="file://${blob}"

ORRERY_WORKER_COMMAND="exec sleep 3600" "${current}" --role all \
  --listen "127.0.0.1:${port}" --otlp-grpc-listen "127.0.0.1:${grpc_port}" \
  >"${work}/current.log" 2>&1 &
server=$!
for _ in $(seq 1 60); do
  curl -fsS "http://127.0.0.1:${port}/healthz" >/dev/null 2>&1 && break
  sleep 1
done
curl -fsS "http://127.0.0.1:${port}/healthz" >/dev/null || {
  echo "this build did not start: see below" >&2
  tail -5 "${work}/current.log" >&2
  exit 1
}

now="$(date +%s)000000000"
curl -fsS -X POST "http://127.0.0.1:${port}/v1/traces" \
  -H 'content-type: application/json' \
  -d '{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"5ab0e8c2d1f74a4f9c3b1e0f7a6d2c11","spanId":"a1b2c3d4e5f60718","name":"n1","startTimeUnixNano":"'"${now}"'","endTimeUnixNano":"'"${now}"'","attributes":[{"key":"user.email","value":{"stringValue":"n1.canary@example.invalid"}}]}]}]}]}' \
  >/dev/null
workspace="$(pg "${db}" 'SELECT id FROM workspaces LIMIT 1' | tr -d '[:space:]')"
# Stopping flushes the archive buffer.
kill "${server}"
wait "${server}" 2>/dev/null || true
server=""

[[ -n "$(find "${blob}/archive" -name '*.seg.zst' -print -quit)" ]] || {
  echo "this build wrote no archive segment" >&2
  exit 1
}

# The previous binary, on the schema-N metadata store and a fresh trace store.
export ORRERY_CLICKHOUSE_DATABASE="${db}_old"
report="${work}/replay.json"
"${previous}" replay --workspace "${workspace}" >"${report}" 2>"${work}/replay.err" || {
  echo "the previous binary aborted the replay: see below" >&2
  tail -5 "${work}/replay.err" >&2
  exit 1
}

python3 - "${report}" "${workspace}" <<'EOF'
import json
import sys

reason = "recorded under other mapping rules"
report = json.load(open(sys.argv[1]))["workspaces"][sys.argv[2]]
if report["records"] < 1 or report["written"] != 0 or report["failed"]:
    sys.exit(f"unexpected replay: {report}")
if report["skipped"].get(reason) != report["records"]:
    sys.exit(f"not every record was skipped as {reason!r}: {report}")
print(f"previous binary skipped {report['records']} record(s): {reason}")
EOF
