# Test-only orrery image and campaign preflight

`orrery.Dockerfile` builds the Rust server from this worktree with its locked
root dependencies, then runs it as UID/GID 10001. The executable is PID 1, so
container stop and kill signals reach it directly. The image accepts the normal
`--role all|api|ingest|worker` flags; no test feature is implicitly enabled.
The build argument `ORRERY_FEATURES` adds test-only cargo features: `failpoints`
builds in the crash points of `orrery_core::failpoint` (chaos scenario C-OR-02),
`test-clock` adds a per-process clock offset (`orrery_core::test_clock`, chaos
scenarios C-CLK-03..06), and `orrery --version` then names each feature
(`+failpoints`, `+test-clock`); release builds never set it.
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

Ports below are chosen dynamically from 30000..32767 when absent, or validated
when explicitly set; [deploy/ports.toml](../ports.toml) gives every lane its range.
The range ends below the Linux ephemeral ports (32768..60999
by default): any outbound connection on the host can take an ephemeral port while
a run has it unpublished, and the TIME-WAIT socket it leaves blocks a Docker
publish for about 60 seconds. Each is bound on all IPv4 interfaces during preflight.
Additional required TCP ports can be supplied as a comma/space separated list
in `ORRERY_CAMPAIGN_REQUIRED_PORTS`. Duplicate and occupied ports fail. A port set
explicitly or required this way binds as a Docker publish does, so a rerun passes the
TIME-WAIT sockets a finished stack's server left; a port the guard picks keeps a plain
bind, since it can take another number. Bind
checks are advisory: another process can acquire a port after preflight, so a
runner must still treat compose bind failures as failures and retry preflight
with a fresh environment. They are not persistent port reservations.

After a teardown a runner confirms the ports with `campaign_guard.py --released`.
It reuses the exports and binds with `SO_REUSEADDR`, as a Docker publish does: a
process still listening fails the check, while the TIME-WAIT sockets of connections
the stack accepted do not. It does not check free disk; the next preflight does.

| Export | Host endpoint derived when absent |
| --- | --- |
| `ORRERY_HTTP_PORT` | `ORRERY_ENDPOINT`, `ORRERY_LISTEN` |
| `ORRERY_GRPC_PORT` | `ORRERY_OTLP_GRPC_LISTEN` |
| `ORRERY_CLICKHOUSE_HTTP_PORT` | `ORRERY_CLICKHOUSE_URL` |
| `ORRERY_CLICKHOUSE_NATIVE_PORT` | Compose native ClickHouse port |
| `ORRERY_POSTGRES_PORT` | `ORRERY_DATABASE_URL` |
| `ORRERY_S3_PORT` | `AWS_ENDPOINT_URL`, `ORRERY_TEST_S3_URL` |
| `ORRERY_INGEST_PORT` | Split-topology ingest HTTP listener |
| `ORRERY_WORKER_PORT` | Split-topology Rust worker metrics/health listener |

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

## Split topology and robustness runner

```bash
just robustness C-CH-01 --seed 42002
just robustness proxy-cut --fault-store postgres --fault-seconds 2 --fault-after 2 --duration 12
just robustness soak --duration 3600 --rate 1 --sample-every 30 --canary-every 10
```

`split.yml` overlays the existing stores with one ingest, API and Rust worker
container built from the H8 Dockerfile in this worktree. `chaos.yml` routes all
three application store links through separate `orrery-faultproxy` containers.
Their control endpoints stay on container loopback; the runner uses a small
Bash HTTP client through `docker exec`, selected by exact project/service
labels. No proxy ports are published. Store DNS is resolved when each proxy
starts; recreating a store with a new IP requires restarting its proxy. This
does not implement the campaign's later DNS-rebinding scenarios.

A proxy fault (`proxy set '<json>'`) can also add a seeded `jitter_ms` around
`latency_ms` (per 1 KiB chunk, as Toxiproxy's latency toxic), or an `http`
object that switches connections accepted after it to an HTTP/1.1-aware relay:
`slowdown_put_percent` answers that share of PUTs `503 SlowDown` without
forwarding them, `truncate_get_percent` cuts that share of `200` GET bodies
half way and closes, and `close_after_response` marks every response
`Connection: close` and closes after it. Choices come from `seed`.
`proxy stats` prints the relay's counters (connections, HTTP requests,
slowdowns, truncations, closes).

The runner always builds both local test images, builds the locked loadgen,
rejects existing resources under its project label, starts fresh project-owned
volumes and `orrery_it_*` databases, migrates and creates a workspace/API key.
Credentials are kept in process environments and captured memory only, never
written to artifacts or printed. Provider credentials are not inherited. No
LLM or Python evaluation worker is started; this scope exercises the three
Rust roles, ingestion and persistence. The shared `orrery` project and
`deploy/.env` are never used or changed.

Each run writes `target/robustness/<UTC-id>/manifest.json`, `ledger.jsonl`,
`samples.jsonl`, `canaries.jsonl` and per-role `metrics/*.prom`. The manifest
contains source Git SHA, source-tree digest and dirty paths, tool versions,
actual image/container IDs, ports, seed, schedule timestamps, load summary,
observed statuses, recovery timings and conservation results. Its repro argv
repeats the workload with a new isolated stack. Wall-clock timestamps, UUIDs
and ports intentionally differ between runs; load identities are seed-derived.
Raw application logs and subprocess stderr are not retained, since bootstrap
commands and future failures could contain credentials. Errors record only
the phase and category. The worktree's source digest records uncommitted inputs;
use a clean commit for authoritative campaign runs. No additional worktree is
created because this branch is already the coordinator-assigned isolated tree.

`C-CH-01` pauses the labelled ClickHouse container for exactly 20 seconds after
five seconds of load, then unpauses it. The defaults send 225 valid single
creates at 5 requests/s with concurrency 32 and 45-second client timeouts.
There are no client retries: 202s may wait for server-side retries/recovery.
Only 202, or 429/503 with a positive integer Retry-After, pass. The manifest
separately counts exchanges overlapping the pause. Fault injection and load
deadlines are monotonic; request and fault correlation uses epoch microseconds.

Conservation reads every 202/409 single-create run through `/api/v1/runs/{id}`
with up to eight concurrent reads. A 409 still counts as acknowledged for this
check but is an unexpected status in this unique-ID workload. Empty, torn,
duplicate-request or non-single ledgers fail instead of producing a false
success. Unresolved IDs after the read deadline are listed explicitly; that
means unreadable by the deadline, not proof of permanent storage loss. This is
identity conservation, not the later canonical field/archive oracle audit.
Recovery records all-role readiness latency and the first successful canary
started after release; it does not claim p99 has returned to baseline.

The stdlib sampler records process RSS from `/proc/1/status`, Docker CPU percent,
all three `/metrics` snapshots, ClickHouse active parts/bytes and merges,
Postgres connections, waiting locks, queue depth and per-table live/dead tuples,
relation sizes and autovacuum time. Dead-tuple ratio is a **bloat estimate**,
not an exact `pgstattuple` measurement. CH uses readonly=1 with HTTP POST
(GET itself forbids changing that setting); PG uses READ ONLY transactions.
The signed S3 inventory counts objects/bytes by prefix and marks inventories
over 10,000 objects incomplete. Probe failures are recorded independently so a
paused ClickHouse cannot stop the other samples. A run requires at least one
successful sample from every source; expected samples failing during a fault
remain visible. Slow sampling skips missed ticks, with actual timestamps.

The canary sends a deterministic known run to `/langsmith/runs` and immediately
checks its identity, name and inline output through the API after a 202. It
records status, write/round-trip latency and readback failures. An immediate
read timeout is an availability observation, separately classified from an
ingest status contract violation; both make the run report a finding. All
acknowledged canaries also undergo post-fault identity conservation. Its interval is
a minimum cadence with one in-flight probe; a slow write does not spawn an
unbounded backlog. SDK, OTLP/gRPC, costs, stats and rule-feedback canaries and
long-soak RSS slope gates remain later H7 extensions.

The load generator caps each run at 100,000 requests (fractional rates permit
long low-rate soaks). During load, the sampler enforces the 80 GiB free-disk
floor. SIGINT/SIGTERM drains/stops the loadgen, resumes a paused store, joins
probes and removes only this project's containers, network and volumes. Proxy
cuts disappear with that project. Cleanup failure makes the manifest fail;
SIGKILL/host loss cannot run cleanup, so use the recorded project label for
manual recovery. Completed manifests persist even on test findings (exit 1).

See [VERIFICATION.md](VERIFICATION.md) for the clean-commit C-CH-01 results,
reproduction command and observed read-availability finding.
