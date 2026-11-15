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
  live|limits|timing|zap|nightly|redteam) ;;
  *) echo 'usage: scripts/security.sh [unit|live|limits|timing|zap|nightly|real-llm|redteam] [args]' >&2; exit 2 ;;
esac

# CI has no deploy/.env. Install only the documented throwaway settings, with
# this lane's isolated project and ports. Never replace an existing configuration.
if [[ ! -f deploy/.env ]]; then
  python3 - <<'PY'
from pathlib import Path
value = Path('deploy/.env.example').read_text()
for old, new in [('18123', '23123'), ('19000', '23900'), ('15432', '23432'), ('18333', '23333')]:
    value = value.replace(old, new)
value += '\nCOMPOSE_PROJECT_NAME=orrery-w4\nORRERY_E2E_PORT=23484\nORRERY_E2E_GRPC_PORT=23317\n'
value += 'ORRERY_E2E_AUTH_PORT=23485\nORRERY_E2E_AUTH_GRPC_PORT=23318\n'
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

limit_regressions() {
  # Linux needs enough descriptors for the full 16,384-connection boundary.
  # macOS runs the lowered case; its shared ephemeral range has only 16,384 ports.
  if [[ "$(uname -s)" == Linux ]]; then ulimit -n 40000; fi
  cargo test --locked --workspace --lib
  cargo test --locked -p orrery-llm --test client -- --include-ignored --test-threads=2
  cargo test --locked -p orrery-core -p orrery-blob -p orrery-ingest \
    -p orrery-queue -p orrery-storage -p orrery-api -p orrery-server \
    --test security_limits -- --include-ignored --test-threads=1
  cargo test --locked -p orrery-ingest --test langsmith --test pricing -- --ignored --test-threads=2
  cargo test --locked -p orrery-storage --test writer --test stats --test experiments \
    --test rollups --test feedback --test query -- --ignored --test-threads=2
  cargo test --locked -p orrery-api --test langsmith_reads --test health --test experiments -- --ignored --test-threads=2
  cargo test --locked -p orrery-queue --test queue -- --ignored --test-threads=2
  cargo test --locked -p orrery-eval --test scheduler -- --include-ignored --test-threads=2
}

if [[ "$lane" == limits || "$lane" == nightly ]]; then
  cargo build --locked --release -p orrery-server
fi

case "$lane" in
  live)
    uv run --directory python --locked pytest security --security-live "$@"
    credential_regressions
    ;;
  limits)
    limit_files=()
    for path in python/security/test_limit*.py; do limit_files+=("${path#python/}"); done
    uv run --directory python --locked pytest "${limit_files[@]}" --security-live --security-heavy "$@"
    limit_regressions
    ;;
  timing)
    uv run --directory python --locked pytest security/test_timing.py --security-live --security-timing "$@"
    ;;
  zap)
    uv run --directory python --locked python -m security.zap
    ;;
  redteam)
    # One red-team round on every attacker surface (python/security/redteam); arguments
    # go to `python -m security.redteam` (--round N --seed S --out DIR --surface NAME).
    # No provider or cloud credential reaches the round or the servers it starts.
    env -u OPENAI_API_KEY -u ANTHROPIC_API_KEY -u OPENROUTER_API_KEY \
      -u AWS_ACCESS_KEY_ID -u AWS_SECRET_ACCESS_KEY -u AWS_SESSION_TOKEN \
      uv run --directory python --locked python -m security.redteam "$@"
    ;;
  nightly)
    uv run --directory python --locked pytest security --security-live --security-heavy --security-real-llm "$@"
    credential_regressions
    limit_regressions
    uv run --directory python --locked python -m security.zap
    ;;
esac
