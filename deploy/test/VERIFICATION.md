# Wave 0f robustness smoke evidence

Verified on 2026-10-29 with Docker/OrbStack on macOS arm64; the test containers
were Linux arm64. No product code under `crates/` was changed for this work.
All runs used isolated Compose projects, fresh databases/volumes and loopback
3xxxx ports, with all three application store links going through fault proxies.

## C-CH-01: clean-commit acceptance run

Source: `588263f39c2f8f439c3726aac315f1e313db2b00`, clean working tree at startup.
Run: `20261029T124752Z-d3ece342`.
Artifacts: `target/robustness/20261029T124752Z-d3ece342/` (local, gitignored).

```sh
scripts/robustness.sh C-CH-01 --seed 42004
```

Defaults: 225 single LangSmith creates, 5 requests/s, concurrency 32, client
request timeout 45 seconds, pause after 5 seconds for 20 seconds, total load
45 seconds. No client retries. Docker's measured pause interval was 20.030465 s,
including the unpause command's completion overhead. End-to-end runner time,
including cached image builds and teardown, was 81.288 s.

| Observation | Result |
| --- | --- |
| Load statuses | 225 HTTP 202; zero 429, 503, 500 or transport failures |
| Exchanges overlapping the pause | 32 HTTP 202 |
| Ingest contract violations | 0 (load and canary) |
| Load conservation | 225 acknowledged, 225 readable, 0 unresolved |
| Canary conservation | 7 acknowledged, 7 readable, 0 unresolved |
| All-role readiness after release | 0.136 s |
| First successful canary started after release | completed at +0.835 s |
| Load throughput | 5.007 requests/s |
| Load p50 / p95 / p99 latency | 142.079 ms / 17,956.863 ms / 19,709.951 ms |
| Successful telemetry samples | 8 per Rust role, PG and blobs; 5 CH |
| Teardown | no project-labelled containers, volumes or networks remained |

All-role readiness and canary recovery are separate measurements, neither a
claim that latency distributions returned to baseline. Three ClickHouse probe
timeouts occurred while paused; the other telemetry sources continued sampling.

### Finding: immediate read availability during the pause

The runner deliberately exits **1** (`result: finding`) for
`canary_immediate_readback_availability`. Canary
`ba7b4ec6-5e13-550c-84ad-e8e3eb2c6138` received HTTP 202 after 96.457 ms just
before the pause. Its immediate API read exceeded the prober's 5-second read
timeout while ClickHouse was paused. The same run was readable in the final
conservation check. Six other canaries completed write/readback successfully.

This is an availability observation under an injected store outage, **not** an
observed ingest status violation or lost acknowledgement. The manifest keeps it
visible instead of silently marking the whole run green. Reproduce with the
command above at the recorded source revision; exact canary/fault overlap can
vary with scheduling. No product fix was attempted.

Artifact SHA-256 checksums:

```text
manifest.json  6d8a07d00ec74bf3c325d3a5563b714ac3f80885582c4f234f40ca6c4913df02
ledger.jsonl    f0795753d0c4d4d01ef442ac497e593dab6dc13b8c3de69ce453269a1a9470d2
canaries.jsonl  9965f9d10624c45d1af353982f2e126aeb42f8d24108642076d89bfd4bffad2f
samples.jsonl   4290de3f1ae69ca8468da80891ec585d2e79b8242b8f755b0540bc15983b940f
```

## Additional verification

```sh
scripts/robustness.sh proxy-cut --fault-store postgres --fault-seconds 2 --fault-after 2 --duration 12 --rate 2 --seed 42003
```

Precommit run `20261029T124610Z-7e259c7f` passed (exit 0): 24 HTTP 202 load
responses, all 24 load and 3 canary acknowledgements readable, zero findings,
all telemetry sources successful, cleanup confirmed. The proxy cut lasted
2.074 s; readiness returned in 0.007 s. Its manifest records the dirty source
digest, so it is supporting control-path evidence rather than the clean-commit
acceptance run.

```sh
scripts/robustness.sh soak --seed 42005 --duration 12 --rate 2
```

Clean-commit run `20261029T124921Z-b49d059c` passed (exit 0): 24 HTTP 202 load
responses, all 24 load and 3 canary acknowledgements readable, zero findings,
all telemetry sources successful, cleanup confirmed. This checks the no-fault
runner path and periodic probes, not long-term stability.

Unit checks reject malformed/ambiguous ledgers, mismatching API identities,
unsafe projects and incomplete cleanup; they distinguish canary read timeouts
from successful ingest acknowledgements and enforce read-only PG probes.
The guard's socket/disk tests and pinned ShellCheck image also passed. Full
`just check` passed, including both Rust workspaces, Python tooling/worker tests,
UI tests/build, license/security gates. `just secrets` found no secrets in the
working tree or reachable history.

Two earlier development C-CH-01 trials (seeds 42001/42002) also read all 225 load
acknowledgements back. The first exposed incorrect harness canary/CH probe
requests, which were fixed before the acceptance run; those draft failures are
not product findings.

## Limits

This is the requested 20-second pause smoke plus infrastructure verification,
not the longer chaos catalog or a 24/72-hour soak. Linux amd64 was not executed.
Conservation checks identity, not canonical merged fields, archives or the full
oracle. PG dead-tuple ratios estimate bloat; S3 inventories cap at 10,000 objects
and mark larger samples incomplete. Rich SDK/OTLP/gRPC, rules/stats/cost canaries,
RSS slope thresholds and exact bloat analysis remain later H7 work. All these
choices are described in [README.md](README.md).
