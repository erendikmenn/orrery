#!/usr/bin/env bash
# Permanent security lanes. The live lanes own and remove their isolated volumes.
set -euo pipefail
cd "$(dirname "$0")/.."

lane="${1:-live}"
if [[ $# -gt 0 ]]; then shift; fi
case "$lane" in
  unit)
    exec uv run --directory python --locked pytest security "$@"
    ;;
  real-llm)
    exec uv run --directory python --locked pytest security/test_real_judge.py --security-real-llm "$@"
    ;;
  live|timing|zap|nightly) ;;
  *) echo 'usage: scripts/security.sh [unit|live|timing|zap|nightly|real-llm] [pytest args]' >&2; exit 2 ;;
esac

# CI has no deploy/.env. Install only the documented throwaway settings, with
# this lane's isolated project and ports. Never replace an existing configuration.
if [[ ! -f deploy/.env ]]; then
  python3 - <<'PY'
from pathlib import Path
value = Path('deploy/.env.example').read_text()
for old, new in [('18123', '44123'), ('19000', '44900'), ('15432', '44432'), ('18333', '44333')]:
    value = value.replace(old, new)
value += '\nCOMPOSE_PROJECT_NAME=orrery-w4\nORRERY_E2E_PORT=44484\nORRERY_E2E_GRPC_PORT=44317\n'
value += 'ORRERY_E2E_AUTH_PORT=44485\nORRERY_E2E_AUTH_GRPC_PORT=44318\n'
Path('deploy/.env').write_text(value)
PY
fi
set -a
# shellcheck disable=SC1091
. deploy/.env
set +a
uv run --directory python --locked python -m security.preflight

mkdir -p target/security
cleanup() {
  docker compose -p "$COMPOSE_PROJECT_NAME" -f deploy/docker-compose.yml down -v
}
trap cleanup EXIT
# Own only this expressly isolated project. Remove data from a previous failed
# lane, so old leases/schedulers cannot affect a fresh no-side-effect oracle.
cleanup
docker compose -p "$COMPOSE_PROJECT_NAME" -f deploy/docker-compose.yml up -d --wait
cargo build --locked -p orrery-server

credential_regressions() {
  cargo test --locked -p orrery-api --test auth --test worker --test attachments \
    --test credentials --test caches -- --ignored --test-threads=3
}

case "$lane" in
  live)
    uv run --directory python --locked pytest security --security-live "$@"
    credential_regressions
    ;;
  timing)
    uv run --directory python --locked pytest security/test_timing.py --security-live --security-timing "$@"
    ;;
  zap)
    uv run --directory python --locked python -m security.zap
    ;;
  nightly)
    uv run --directory python --locked pytest security --security-live --security-timing --security-real-llm "$@"
    credential_regressions
    uv run --directory python --locked python -m security.zap
    ;;
esac
