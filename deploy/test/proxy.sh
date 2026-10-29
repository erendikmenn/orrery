#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == set ]]; then
  payload="${2:?fault JSON is required}"
  exec 3<>/dev/tcp/127.0.0.1/39002
  printf 'PUT /fault HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: %s\r\nConnection: close\r\n\r\n%s' "${#payload}" "$payload" >&3
  IFS= read -r status <&3
  [[ "$status" == 'HTTP/1.1 200 '* ]]
  exit
fi
read -r upstream _ < <(getent ahostsv4 "${ORRERY_PROXY_UPSTREAM:?upstream is required}")
exec /usr/local/bin/orrery-faultproxy --listen 0.0.0.0:39001 \
  --control 127.0.0.1:39002 --upstream "${upstream}:${ORRERY_PROXY_PORT:?port is required}"
