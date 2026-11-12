# Robustness lanes

Run from the repository root. `scripts/robustness.sh` reads `deploy/.env`
and refuses occupied ports, a shared project, or less than 80 GiB free space.
The assigned worktree uses `COMPOSE_PROJECT_NAME=orrery-w5` and host ports
26000–26999. Default campaign projects use the separate range 30000–32767. Both stay below
the Linux ephemeral ports: see [deploy/ports.toml](../../deploy/ports.toml).
The runner owns only resources with its exact project label. Every run creates
fresh databases, builds the current test images, and destroys its volumes.
No product runtime code or provider calls are involved. This overlay has one
ingest process and is not the RB T3 topology: it has no Caddy, second ingest,
separate metrics listener or pair of Python evaluator workers.

```sh
scripts/robustness.sh C-CH-01 --seed 1
scripts/robustness.sh C-CH-01 --seed 2
scripts/robustness.sh C-CH-01 --seed 3
```

The 63 [chaos specifications](chaos/) record fault, schedule, single-create load,
client statuses, recovery deadline and coverage. Sixty-one are executable. Fourteen
are single docker or proxy actions of `soak/catalog.py`: C-CH-01/02/03/04/09/10/11,
C-PG-01/02, C-S3-01/02, C-OR-03/04/09. The other 47 name a scenario class of
`soak/scenarios.py` (the TOML's `fault.action`), which adds what its RB row asks
beyond one action: a compose overlay under `deploy/test/chaos/` (second processes,
store limits, tmpfs or file:// blob roots), side work in the fault window (raw
client sockets, HTTP/2 cancels, SDK clients, real `orrery-worker` processes on the
host, reaching the split roles through a path router as RB T3's balancer would, a
retrying balancer, `orrery admin` in the API container) and its own checks
after the archive audit, reported under `scenario_checks` and failing the run as
`scenario:<name>` findings. Each TOML's `coverage` says what its run proves and
which part of the RB row it leaves out. Blocked IDs (C-CLK-07, C-WK-07)
exit 2 with their missing prerequisite, before starting containers. All runs are
bounded **single-create variants** at the base load, not RB's mixed load.
Catalog parameters are authoritative; command-line load/fault overrides apply
only to `soak` and `proxy-cut`, not named catalog entries.

C-OR-02 builds the orrery image with `--features failpoints`
(`orrery_core::failpoint`), arms one point at a time in a container's
`/tmp/orrery-failpoints`, pauses the load generator while it is armed, and checks
each point's own outcome after the restart; the provider point is not run.

C-CH-01 now stops ClickHouse for the catalog's 60 seconds. The earlier runner's
20-second pause was a different smoke. C-CH-02 pauses it for 45 seconds. The
TCP proxy's latency applies to each forwarded chunk, not to each HTTP request.
C-S3-02 therefore records a transport-latency variant. HTTP-aware faults
(C-S3-03/04, C-RES-03) apply to connections the proxy accepts after they are set,
so the scenario drops the existing ones first. C-CLK-03..06 build the image with
`--features test-clock` and offset each process's clock through
`/tmp/orrery-clock-offset-ms`; the audit's receive-time bound widens by that offset.
C-WK-06 starts the D10 provider stub: an OpenAI-compatible HTTPS server on the
Docker host's bridge address, trusted through a run-local test CA added to the
image's bundle, with a throwaway master key and fake credential; its test keys are
deleted when the run ends.
The proxy sets `TCP_NODELAY` on both sockets, so it adds no delay of its own to
small writes; store round trip times from before that change include about 83 ms
of Nagle and delayed-ACK stalls, and are not comparable with later runs.

The catalog's 30-second recovery bound comes from C-CH-01/02. RB leaves many
other deadlines blank: those entries explicitly use a **provisional harness
policy**, not an invented product requirement. They must not be activated as
full acceptance evidence without coordinator review. In particular, there is
no measured baseline p99 during these low-rate correctness runs.

## Audit and artifacts

Each run prints its directory under `target/robustness/`. The manifest records
revision, dirty paths, source digest, images, ports, seed, schedule, statuses,
recovery timings, audit violations and cleanup. The ledger and sampled metrics
are retained beside it. A finding exits 1; missing implementations exit 2.
Infrastructure errors never count as scenario passes.

An infrastructure error's `error` field names the phase, the failed `step`, its
`exit_code` (null for a timeout) and a `reason`. Subprocess output is never kept:
the step is built from fixed words and the reason is a fixed marker or exit code.
A cleanup failure is recorded as `cleanup_error`; after an otherwise finished run
it is also the `error`, and `result_before_cleanup` keeps the verdict it replaced.

Before it starts its stores, a run waits (up to an hour) until fewer than three
other `orrery*` compose projects run on the host, the campaign's limit across all
lanes; `timings.stack_slot_wait_seconds` records how long.

Container steps have a 600 second bound because they wait for a sync of the whole
Docker filesystem. Behind 6 GiB of unsynced writes a no-op `docker run --rm` took
62.6 s on the campaign host, against 0.26 s on a quiet disk, so a linker or image
export elsewhere on the host can hold any `stop`, `run`, `up` or `down` for minutes.
A step of 20 s or more is listed by name and duration in `slow_steps`. Such a run
may have a stretched fault schedule: read `fault_duration_seconds` beside it, and
prefer a host with no bulk writers on the Docker disk.

Every acknowledged single-create operation is checked, without sampling:

1. Match its full request BLAKE3 to a raw archive body. Validate segment checksum,
   envelope, workspace/key framing and received/request-ID timestamps.
2. Compare the archived body's fields with the ledger's field hashes.
3. Use `orrery_oracle.merge` and the public run read to compare name, type, tags,
   dotted order, identities, start/end times, inputs, outputs and status.
4. Rebuild ClickHouse from the entire workspace archive and compare normalized
   API snapshot SHA-256 digests for all acknowledged load runs.
5. Merge every archived event of those runs with the Rust reference merge
   (`MergedRun::merge`, `crates/orrery-core/examples/mergecheck.rs`, built by the
   runner) as a third opinion: any field on which the oracle, the Rust merge and
   the live read do not all agree is the `model_rust_live_merge_split` finding,
   listed per run and field under `audit.third_opinion` (campaign rule O1).

The preliminary 30-second read sweep reports unattempted IDs separately as an
incomplete measurement, never as observed loss. The subsequent full archive/field
audit must still read every acknowledged load operation. Canary sweep incompleteness
fails the run because canaries do not have that second body/field audit.

Zero acknowledgements cannot produce a passing audit. Errors include request
and run IDs and the mismatched field. Immediate reads during a store outage are
reported separately; final read-back and archive checks decide durability.
Expected connection failures during ingest process termination are distinct
from HTTP errors. All 429/503 responses must carry a positive `Retry-After`.
The canary establishes recovery; a missing successful post-fault canary fails.

Limits: this does not prove all nine RB invariants. It does not audit feedback,
attachments, job leases, field updates, SDK retries or metric conservation. Replay reads every archived record, but the API
digest covers acknowledged load runs, not an exhaustive phantom/difference-set
proof for unacknowledged writes. Canary IDs get a final read check but are not
part of the loadgen body's archive join. Archive object GETs are bounded to
2 MiB; oversized fixtures fail rather than silently truncate or sample.

Export compact results, with manifest and ledger digests, after a campaign:

```sh
uv run --directory python --locked python tools/export_robustness.py
```

Attempts without a verdict stay visible as `"verdict_valid":false`. That covers
infrastructure errors and fault windows more than 60 s past their schedule,
such as a host that slept mid-run. Current results are in
[robustness-results.jsonl](../../docs/robustness-results.jsonl), and their
reading is in [the findings](../../docs/robustness-findings.md).

## Upgrade and restore

Build the pinned previous image inside ignored worktree output:

```sh
mkdir -p target/robustness/previous
git archive 82c9724 | tar -x -C target/robustness/previous
cp deploy/test/orrery.Dockerfile target/robustness/previous/campaign.Dockerfile
docker build -f target/robustness/previous/campaign.Dockerfile \
  -t orrery-campaign-backend:82c9724 target/robustness/previous
scripts/robustness.sh U-01 --seed 1
scripts/robustness.sh U-02 --seed 1
scripts/robustness.sh U-05 --seed 1
# Full rolling window, intentionally low rate:
scripts/robustness.sh U-05 --seed 1 --rolling-seconds 1800 --rolling-rate 1
scripts/robustness.sh U-06 --seed 1
scripts/robustness.sh B-01 --seed 1
scripts/robustness.sh B-03 --seed 1
```

U-01 seeds old stores, migrates them with the current binary, and compares the
old and new API snapshots. U-02 also writes with the new binary and replays
both archive generations. These are small fixtures, not the 100,000-run corpus.

U-05 replaces the current ingest process with N-1 while current API/worker
processes continue. It uses 150 writes over 30 seconds and records that the
30-minute gate is **not** met at that default. `--rolling-seconds 1800`
selects the full window; `--rolling-rate` accepts 1–5 requests/s. Its archive
and field audit covers every rolling write. U-06 requires a recognized migration refusal,
not merely an arbitrary nonzero Docker exit, and checks unchanged read-backs.
Both use `--migrate false` on long-running roles after the current migrator.

B-01 stops every server role, dumps Postgres in custom format, takes a native
ClickHouse S3 backup, and copies every blob plus backup object to local files.
It destroys the entire Compose project and its volumes, creates fresh containers,
restores blobs/Postgres/ClickHouse, verifies every object's SHA-256 and compares
API snapshots. It also compares row digests for every public Postgres table
and the raw ClickHouse run, feedback and attachment tables while roles are
stopped, so API projections cannot hide omitted metadata or raw events. Per-store timings and readiness RTO are recorded. B-03 drops
only this disposable ClickHouse database, migrates a fresh one, replays all
workspace records and compares the same snapshot. Neither is a million-event
volume drill. All fixtures are synthetic, with no real BYOK credentials.

## Load comparison

```sh
uv run --directory python python tools/robustness_preflight.py
uv run --directory python python tools/compare_robustness.py baseline.json current.json
```

The precheck reports AC power, one-minute load, build activity and other
containers' CPU use. Run timing lanes under `caffeinate -dimsu` only after it
passes. The comparator requires the same machine/workload, passing idle and
correctness evidence, and exactly three positive finite measurements. It
compares median throughput, p50 and p99 using an inclusive ±10% band. A single
comparison does not establish two consecutive passing nightlies. Baseline
schema and execution status are recorded in [benchmarks](../../docs/benchmarks.md).
