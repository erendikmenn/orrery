#!/usr/bin/env bash
# Runs one mutation group of .cargo/mutant-groups.toml and scores it against
# its threshold. `just mutants` calls this script. A group with `needs_stack`
# runs against its own compose project, named by COMPOSE_PROJECT_NAME
# (deploy/.env or the environment, default orrery-mutants), which this script
# starts and, unless it was already running, removes with its data afterwards.
# The dev project `orrery` is refused because of that removal.
#
# Usage: scripts/mutants.sh                   list the groups
#        scripts/mutants.sh count             count the mutants of every group
#        scripts/mutants.sh <group> [args]    run a group (args: --jobs N, or
#                                             cargo mutants flags; those make
#                                             the result partial, not a gate)
#
# Exit status: 0 thresholds met, 1 a threshold missed, 2 usage, 3 unfinished.
set -euo pipefail

cd "$(dirname "$0")/.."

if [[ -f deploy/.env ]]; then
  set -a
  # shellcheck disable=SC1091
  . deploy/.env
  set +a
fi

mutants() {
  uv run --directory python --locked python tools/mutants.py "$@"
}

case "${1:-}" in
  "")
    mutants groups
    exit
    ;;
  count)
    mutants count
    exit
    ;;
esac

group="$1"
shift

stack=0
mutants needs-stack "${group}" || stack=$?
case "${stack}" in
  0) ;;
  1)
    exec nice -n 10 uv run --directory python --locked python tools/mutants.py \
      run "${group}" "$@"
    ;;
  *) exit "${stack}" ;;
esac

project="${COMPOSE_PROJECT_NAME:-orrery-mutants}"
if [[ "${project}" == orrery ]]; then
  echo "error: mutants removes its stack afterwards, set COMPOSE_PROJECT_NAME" >&2
  exit 2
fi
compose=(docker compose -p "${project}" -f deploy/docker-compose.yml)

remove_stack() {
  "${compose[@]}" down -v
}
if [[ -z "$("${compose[@]}" ps -q)" ]]; then
  trap remove_stack EXIT
fi
"${compose[@]}" up -d --wait

# The same settings as scripts/test-integration.sh, whatever the shell holds:
# a real AWS session must never reach the local store.
unset AWS_PROFILE AWS_SESSION_TOKEN AWS_CONFIG_FILE AWS_SHARED_CREDENTIALS_FILE
export ORRERY_CLICKHOUSE_URL="http://127.0.0.1:${ORRERY_CLICKHOUSE_HTTP_PORT:-18123}"
export ORRERY_DATABASE_URL="postgres://${ORRERY_POSTGRES_USER:-orrery}:${ORRERY_POSTGRES_PASSWORD:-orrery-dev}@127.0.0.1:${ORRERY_POSTGRES_PORT:-15432}/${ORRERY_POSTGRES_DB:-orrery}"
export ORRERY_TEST_S3_URL="s3://${ORRERY_S3_BUCKET:-orrery-test}"
export AWS_ENDPOINT_URL="http://127.0.0.1:${ORRERY_S3_PORT:-18333}"
export AWS_ACCESS_KEY_ID="${ORRERY_S3_ACCESS_KEY_ID:-orrery}"
export AWS_SECRET_ACCESS_KEY="${ORRERY_S3_SECRET_ACCESS_KEY:-orrery-dev-secret}"
export AWS_REGION="us-east-1"
export AWS_ALLOW_HTTP="true"

status=0
nice -n 10 uv run --directory python --locked python tools/mutants.py \
  run "${group}" "$@" || status=$?
exit "${status}"
