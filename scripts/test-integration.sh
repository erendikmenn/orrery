#!/usr/bin/env bash
# Runs the integration tests (`cargo test -- --ignored`) against the
# containers of deploy/docker-compose.yml: ClickHouse, Postgres and the
# S3-compatible object store (SeaweedFS). `just test-integration` calls
# this script, and so does CI. Extra arguments go to the test binaries;
# ORRERY_TEST_PACKAGES (`-p orrery-api -p orrery-meta`) narrows the run to
# some crates (the merge gate, scripts/merge-gate.sh).
#
# The S3 test reads the standard AWS_* variables; they are set here from
# the compose settings (deploy/.env when present, else the defaults of
# deploy/.env.example), never inherited, so a real AWS session in the
# shell is never sent to the local store.
set -euo pipefail

cd "$(dirname "$0")/.."

if [[ -f deploy/.env ]]; then
  set -a
  # shellcheck disable=SC1091
  . deploy/.env
  set +a
fi

docker compose -f deploy/docker-compose.yml up -d --wait

unset AWS_PROFILE AWS_SESSION_TOKEN AWS_CONFIG_FILE AWS_SHARED_CREDENTIALS_FILE
export ORRERY_TEST_S3_URL="s3://${ORRERY_S3_BUCKET:-orrery-test}"
export AWS_ENDPOINT_URL="http://127.0.0.1:${ORRERY_S3_PORT:-18333}"
export AWS_ACCESS_KEY_ID="${ORRERY_S3_ACCESS_KEY_ID:-orrery}"
export AWS_SECRET_ACCESS_KEY="${ORRERY_S3_SECRET_ACCESS_KEY:-orrery-dev-secret}"
export AWS_REGION="us-east-1"
export AWS_ALLOW_HTTP="true"

# shellcheck disable=SC2086
cargo test ${ORRERY_TEST_PACKAGES:---workspace} --locked -- --ignored "$@"
