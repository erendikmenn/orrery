# Test-only orrery image and campaign preflight

`orrery.Dockerfile` builds the Rust server from this worktree with its locked
root dependencies, then runs it as UID/GID 10001. The executable is PID 1, so
container stop and kill signals reach it directly. The image accepts the normal
`--role all|api|ingest|worker` flags; no test feature is implicitly enabled.
The Dockerfile-specific context allowlist excludes secrets, reports, host build
outputs and the independent Rust harness. It supports Linux arm64 and amd64 via
native builds or Docker Buildx; verification on one architecture does not prove
the other. See [IMAGES.md](IMAGES.md) for digest pins and test-only licensing.

This image contains the Rust backend. The current backend has no built SPA
serving implementation, and the Python evaluator remains a separate process;
this image does not install either frontend tooling or Python. Split roles
require a separately provisioned Python worker, shared URL signing key (supplied
in the environment), and migrations applied before starting them. Do not bake
credentials or provider keys into image arguments, layers or compose files.

## Guard contract

Run from the repository root in Bash:

```bash
source scripts/lib/campaign-guard.sh
export ORRERY_CAMPAIGN_SUITE=harness
campaign_guard || exit 1
```

The guard always refuses `orrery` and any project name outside
`orrery-campaign-<suite>-<n>`, even if `ORRERY_CAMPAIGN` was not set. An absent
project name becomes `orrery-campaign-${ORRERY_CAMPAIGN_SUITE:-harness}-$$`.
It checks at least 80 GiB free on `ORRERY_CAMPAIGN_DISK_PATH` (default current
filesystem); there is no bypass or lower threshold. It needs Bash and Python
3.11 or later, using only the standard library. Execute the script directly
for validation alone; source it and call `campaign_guard` to retain exports.

Ports below are chosen dynamically from 30000..39999 when absent, or validated
when explicitly set. Each is bound on all IPv4 interfaces during preflight.
Additional required TCP ports can be supplied as a comma/space separated list
in `ORRERY_CAMPAIGN_REQUIRED_PORTS`. Duplicate and occupied ports fail. Bind
checks are advisory: another process can acquire a port after preflight, so a
runner must still treat compose bind failures as failures and retry preflight
with a fresh environment. They are not persistent port reservations.

| Export | Host endpoint derived when absent |
| --- | --- |
| `ORRERY_HTTP_PORT` | `ORRERY_ENDPOINT`, `ORRERY_LISTEN` |
| `ORRERY_GRPC_PORT` | `ORRERY_OTLP_GRPC_LISTEN` |
| `ORRERY_CLICKHOUSE_HTTP_PORT` | `ORRERY_CLICKHOUSE_URL` |
| `ORRERY_CLICKHOUSE_NATIVE_PORT` | Compose native ClickHouse port |
| `ORRERY_POSTGRES_PORT` | `ORRERY_DATABASE_URL` |
| `ORRERY_S3_PORT` | `AWS_ENDPOINT_URL`, `ORRERY_TEST_S3_URL` |

Derived endpoints use `127.0.0.1`; the generated Postgres URL uses only the
existing fake local-dev `orrery:orrery-dev` credentials and `orrery` database.
If a suite uses different credentials or database names, pass its complete
Postgres URL in the environment. Existing URL/listener overrides must reference
the corresponding selected loopback port; stale URLs to the shared stack fail
closed. The guard exports `ORRERY_CAMPAIGN=1` and prints no endpoint/credential
values. Do not invoke it with shell tracing enabled. Record project/ports in the
run manifest without recording database URLs or other credential-bearing values.
The guard never changes `deploy/.env`, starts services or deletes anything.

## Build and isolated smoke

```bash
source scripts/lib/campaign-guard.sh
export ORRERY_CAMPAIGN_SUITE=image
campaign_guard || exit 1
docker build -f deploy/test/orrery.Dockerfile -t orrery-campaign-harness:test .
compose=(docker compose --env-file /dev/null -p "$COMPOSE_PROJECT_NAME"
  -f deploy/docker-compose.yml -f deploy/test/smoke.yml)
trap '"${compose[@]}" down -v' EXIT
"${compose[@]}" up -d --wait clickhouse postgres orrery
# Retry readiness while the first startup applies migrations.
for attempt in {1..60}; do
  if curl --fail --silent "$ORRERY_ENDPOINT/readyz"; then break; fi
  sleep 1
done
curl --fail --silent "$ORRERY_ENDPOINT/readyz"
"${compose[@]}" exec -T orrery id -u  # 10001
```

The smoke overlay pins the backend image tag locally, binds only host loopback,
sets the backend root filesystem read-only, drops all capabilities, prevents
privilege escalation, caps memory/CPU and puts blobs on a 64 MiB tmpfs. It uses
its own compose-labelled database volumes; the cleanup trap is scoped to the
validated project. Never use it with project `orrery`. Never prune shared Docker
resources. The smoke's dependency credentials are deliberately fixed fake
local-dev values, so run it in a clean environment without custom database
credential overrides. No S3 service or real provider is needed for this smoke.

For a disk-full drill, reduce the blob tmpfs size and ingest through the harness;
never fill a host mount. For kill/restart tests, select only containers carrying
`com.docker.compose.project=$COMPOSE_PROJECT_NAME`, and keep the project's store
volumes until recovery is verified. Configure DNS overrides through the test
container's compose `dns:` setting. For TLS hostname tests, mount a test CA bundle
inside the container at `/etc/ssl/certs/ca-certificates.crt`; leave the host trust
store unchanged. These are building blocks: the smoke does not claim to execute
the full split, disk-full, DNS, TLS or recovery campaign.

## Guard checks

```bash
python3 -m unittest discover -s scripts/lib -p 'test_*.py'
shellcheck scripts/lib/campaign-guard.sh
```

The stdlib tests check the inclusive disk floor, shared-project refusal, dynamic
allocation, real occupied sockets, malformed/duplicate ports and stale URLs.
On machines without ShellCheck, run the pinned lint image listed in IMAGES.md
with `scripts/lib` mounted read-only at `/scripts` and pass
`/scripts/campaign-guard.sh`. It needs no ports or host credentials.
