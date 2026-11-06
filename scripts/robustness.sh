#!/usr/bin/env bash
# Never trace this script: the runner creates short-lived authentication secrets.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -f deploy/.env ]]; then
  set -a
  source deploy/.env
  set +a
fi
# shellcheck source=scripts/lib/campaign-guard.sh
source scripts/lib/campaign-guard.sh
export ORRERY_CAMPAIGN_SUITE=robustness
campaign_guard
exec uv run --directory python --locked python tools/run_robustness.py "$@"
