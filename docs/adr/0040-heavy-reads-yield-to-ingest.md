# 0040. Heavy reads yield to ingest

- **Status:** Accepted
- **Date:** 2026-11-14

## Context

Chaos scenario C-CH-06 (RB 5.3) runs twelve concurrent 7-day project
statistics reads for 60 s beside single-create ingest, on a ClickHouse with
2 GiB of memory and, in the split chaos topology, two CPUs. RB's target is an
ingest p99 at most twice the 25 s before. Every run failed it: 106.9 to
136.8 ms against 33.3 to 35.6 ms in the chaos lane's three runs at 72ad59b4,
145.0 against 34.9 ms at d0d846ce (evidence `store-2026-11/chaos/`). The reads
all answered 200, ClickHouse was never OOM-killed: memory was not the problem,
CPU was.

A process already ran at most four heavy reads at once (`ORRERY_CLICKHOUSE_HEAVY_READS`),
each with ClickHouse's default `max_threads`, the server's cores. On two cores,
four such reads take every core from the inserts and identity lookups of
ingest. Measured on the w5 lane with the scenario's load against a 2-CPU,
2 GiB ClickHouse (`k4repro.py`, evidence `store-2026-11/k4/`):

| Heavy reads | `max_threads` | Priority | Ingest p99 during / before |
| --- | --- | --- | --- |
| 4 | server (2) | none | 3.61 |
| 4 | 1 per read (trial at 4) | none | 2.9 (C-CH-06 trial, 109 / 36 ms) |
| 2 | 1 | none | 2.54 |
| 1 | 1 | none | 1.10, 1.74 |
| 4 | server (2) | 8 | 3.16 |
| 1 (sized) | 1 (sized) | 8 | 0.99, 1.22 |

A refusal at once for every read past the turns made the scenario's readers,
which do not wait for `Retry-After`, open some 1,000 connections a second:
30,445 failed on the host's ephemeral ports and only 13 reads were served.

## Decision

1. **Heavy reads take half the server's cores.** Unless
   `ORRERY_CLICKHOUSE_HEAVY_READ_THREADS` names a thread count, a server
   process asks ClickHouse once as it starts for its `max_threads` (its cores,
   cgroup limits included), again every 5 s until it answers, and gives its
   heavy reads half of them together: at most `ORRERY_CLICKHOUSE_HEAVY_READS`
   turns, each with an equal share as its `max_threads`, and fewer turns where
   the half cannot cover them, never fewer than one. On two cores that is one
   read of one thread; on 32, four reads of four. A read never waits for the
   sizing; until it ran, reads take the server's threads.
   Sizing reserves the entire reduction in turns, waiting for turns already
   in use to return, before retiring them and publishing the cached thread
   count. Cancelling a pending sizing attempt releases its reservations and
   leaves the cache uninitialized, so a retry cannot retire turns twice.
   A queued read selects the published thread share after acquiring its turn,
   so it uses sizing that completed while it waited.
2. **Heavy reads yield to everything else.** With
   `ORRERY_CLICKHOUSE_HEAVY_READ_PRIORITY` above 1 (default 8), every query of
   the process, inserts included, carries ClickHouse `priority = 1`, and a
   heavy read carries the configured lower priority: ClickHouse pauses it
   while a query of higher priority runs.
3. **Excess heavy reads answer 503 with `Retry-After`.** A heavy read that
   finds every turn taken waits in a bounded queue
   (`ORRERY_CLICKHOUSE_HEAVY_READ_QUEUE`, default 64 waiting reads) within its
   read deadline, as before. Past the queue it is refused at once as
   unavailable: 503 `unavailable` with `Retry-After`. A request's own heavy
   reads (statistics read three) each take a place.
4. RB's threshold stays as it is. The memory cap per query
   (`ORRERY_CLICKHOUSE_MAX_QUERY_MEMORY_BYTES`) is unchanged.

## Consequences

- Ingest keeps its latency under analytic load; analytic reads are slower on a
  small server. On C-CH-06's two cores a statistics request takes about 3.6 s
  under twelve concurrent readers instead of 2.4 s, and about 210 instead of
  300 are served in 60 s.
- The limits are per process. Several API processes on one ClickHouse each take
  half of it; their operator lowers `ORRERY_CLICKHOUSE_HEAVY_READS` or sets the
  threads.
- A ClickHouse busy with higher-priority queries can hold a heavy read past its
  deadline: it then answers 503, as a slow read always did.
- Rule scans (changed runs) are heavy reads and yield to ingest too.
- Sizing asks the server once per process; while it cannot, heavy reads run
  with the server's default threads and all their turns.
- Measured again with these defaults on the 2-CPU ClickHouse of the w5 lane:
  0.83 and 1.18 times the baseline (`k4/final-defaults-*.json`).

## Alternatives considered

- **Loosen the threshold.** Refused by the decision: RB's target stands.
- **Fewer turns alone.** One read of one thread reached 1.10 and 1.74 times the
  baseline in two runs: too close to the limit to hold over seeds.
- **Priority alone.** Four reads of the server's threads at priority 8 still
  reached 3.16 times: a running read holds its cores.
- **Refuse every read past the turns.** Clients that retry at once spin; the
  measured run exhausted the host's ephemeral ports. A queue absorbs a burst,
  and its bound still refuses a flood.
- **ClickHouse workloads (`CREATE WORKLOAD`).** Server-side CPU scheduling by
  workload is the stronger tool, but it needs global DDL privileges and
  per-deployment setup; the settings above work with the database user orrery
  already has.
- **`os_thread_priority`.** Needs `CAP_SYS_NICE` in the ClickHouse container,
  which neither the compose file nor a managed ClickHouse grants by default.
