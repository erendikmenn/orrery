#!/usr/bin/env bash
# Source this file, then call campaign_guard before starting a campaign stack.
# Executing it performs a check only; exports persist only when sourced.
# Requires Bash and Python >= 3.11. Never enable shell tracing with real secrets.

campaign_guard() {
  local helper ports
  helper="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/campaign_guard.py" || return 1
  if ! command -v python3 >/dev/null 2>&1; then
    printf '%s\n' 'campaign guard: python3 is required' >&2
    return 1
  fi
  export COMPOSE_PROJECT_NAME="${COMPOSE_PROJECT_NAME:-orrery-campaign-${ORRERY_CAMPAIGN_SUITE:-harness}-$$}"
  ports="$(python3 "$helper")" || return 1
  read -r ORRERY_HTTP_PORT ORRERY_GRPC_PORT ORRERY_CLICKHOUSE_HTTP_PORT \
    ORRERY_CLICKHOUSE_NATIVE_PORT ORRERY_POSTGRES_PORT ORRERY_S3_PORT \
    ORRERY_INGEST_PORT ORRERY_WORKER_PORT <<< "$ports"
  export ORRERY_HTTP_PORT ORRERY_GRPC_PORT ORRERY_CLICKHOUSE_HTTP_PORT
  export ORRERY_CLICKHOUSE_NATIVE_PORT ORRERY_POSTGRES_PORT ORRERY_S3_PORT
  export ORRERY_INGEST_PORT ORRERY_WORKER_PORT
  export ORRERY_CAMPAIGN=1
  export ORRERY_ENDPOINT="${ORRERY_ENDPOINT:-http://127.0.0.1:${ORRERY_HTTP_PORT}}"
  export ORRERY_LISTEN="${ORRERY_LISTEN:-127.0.0.1:${ORRERY_HTTP_PORT}}"
  export ORRERY_OTLP_GRPC_LISTEN="${ORRERY_OTLP_GRPC_LISTEN:-127.0.0.1:${ORRERY_GRPC_PORT}}"
  export ORRERY_CLICKHOUSE_URL="${ORRERY_CLICKHOUSE_URL:-http://127.0.0.1:${ORRERY_CLICKHOUSE_HTTP_PORT}}"
  # Only obviously fake local-dev credentials are synthesized. Pass a complete URL
  # in the environment when a campaign uses different Postgres credentials.
  export ORRERY_DATABASE_URL="${ORRERY_DATABASE_URL:-postgres://orrery:orrery-dev@127.0.0.1:${ORRERY_POSTGRES_PORT}/orrery}"
  export AWS_ENDPOINT_URL="${AWS_ENDPOINT_URL:-http://127.0.0.1:${ORRERY_S3_PORT}}"
  export ORRERY_TEST_S3_URL="${ORRERY_TEST_S3_URL:-http://127.0.0.1:${ORRERY_S3_PORT}}"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  campaign_guard "$@"
fi
