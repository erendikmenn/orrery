# Benchmarks

Measurements of the trace storage layer (`crates/orrery-storage`) against a
real ClickHouse. They are a baseline for the physical layout of
[data model 5.6](contracts/data-model.md#56-implementation-in-clickhouse)
and the write path of [architecture 5.1](architecture.md#51-langsmith-sdk-ingest),
not a promise for other hardware: rerun them after changing the schema, the
writer or the queries, and update this page with the date and the machine.

## How to run

```sh
just dev-up
cargo bench -p orrery-storage --bench storage
```

The benchmark ([`benches/storage.rs`](../crates/orrery-storage/benches/storage.rs))
creates fresh `orrery_bench_<uuid>` databases and drops them at the end
(`ORRERY_BENCH_KEEP=1` keeps them). Sizes and tuning come from environment
variables: `ORRERY_BENCH_EVENTS` (1,000,000), `ORRERY_BENCH_COMPARE_EVENTS`
(200,000), `ORRERY_BENCH_COMPARE_WRITERS` (`64,512,2048`),
`ORRERY_BENCH_WRITERS` (2,048), `ORRERY_BENCH_BATCH` (100 events per
request), `ORRERY_BENCH_ITERATIONS` (50), `ORRERY_BENCH_CONCURRENCY` (8
inserts at once), `ORRERY_BENCH_MAX_BATCH_BYTES` (8 MiB) and
`ORRERY_BENCH_FLUSH_MS` (250).

### Workload

Deterministic synthetic LangSmith-style traces: a `chain` root with an
`llm`, a `tool` and another `llm` child, each run sending a start and an end
event (8 events per trace), with `dotted_order`, tags, user metadata, a
thread id on every fourth trace, a model, tokens and cost on the `llm` runs,
JSON inputs and outputs of 20 to 40 words (about 0.6 KB per event), 1 %
failed roots and 1 % of root inputs containing the word "refund". Start
times are spread uniformly over the last 7 days in one project of one
workspace. Producers are concurrent tasks that each send requests of 100
events and wait for the acknowledgement before sending the next, as SDK
background threads do.

## Environment (2026-10-28)

| | |
| --- | --- |
| Machine | Apple M4 Max (16 cores), 128 GB, macOS 27.0.1 |
| Containers | OrbStack (Docker 29.8.2), VM with 16 CPUs and 31.4 GiB |
| ClickHouse | `clickhouse/clickhouse-server:26.8` (26.8.36.3), the compose defaults |
| orrery | Rust 1.94.0, `bench` profile, HTTP to ClickHouse with LZ4, `RowBinary` with schema validation |
| Writer | default `WriterConfig`: 100,000 rows or 8 MiB or 250 ms per group, 256 MiB buffer, 8 inserts at once |

The benchmark client, the ClickHouse container and its storage share one
machine, so absolute numbers are optimistic for network latency and
pessimistic for CPU contention.

## Results

### Write strategies

200,000 events per strategy (40,000 for one insert per request, which
creates two parts per request and would otherwise reach ClickHouse's
too-many-parts limit), 100 events per request:

| Producers | Strategy | Events/s | Request p50 ms | Request p99 ms |
| --- | --- | --- | --- | --- |
| 64 | group-commit writer | 17,148 | 344 | 527 |
| 64 | ClickHouse `async_insert` (`wait_for_async_insert=1`) | 20,406 | 283 | 668 |
| 64 | one `INSERT` per request | 18,889 | 276 | 481 |
| 512 | group-commit writer | 92,924 | 348 | 499 |
| 512 | ClickHouse `async_insert` | 87,143 | 344 | 753 |
| 512 | one `INSERT` per request | 58,427 | 465 | 645 |
| 2,048 | group-commit writer | 162,518 | 666 | 997 |
| 2,048 | ClickHouse `async_insert` | 124,386 | 483 | 1,375 |
| 2,048 | one `INSERT` per request | 5,106 | 434 | 4,257 |

Across repeated runs the group-commit writer's throughput varied by under
10 %, while `async_insert` at 2,048 producers measured 26,000 and 124,000
events/s in two runs, with a p99 up to 4.2 s (its flush is adaptive and
server-wide).

### Ingest through the group-commit writer

1,000,000 events (500,000 runs, 125,000 traces) from 2,048 producers in
4.60 s: **217,603 events/s**, request latency p50 738 ms, p99 1,015 ms, 23
active parts in `run_events` and `runs` right after ingest.

Insert concurrency is the main writer knob once producers saturate it (same
workload): 4 inserts at once reached 146,000 events/s, 8 reached 224,000 and
16 reached 300,000, with more parts per second. Row validation
(`RowBinaryWithNamesAndTypes`) costs about 4 %, so it stays on.

### Query latency

On the 1,000,000-event data, 50 iterations each after one warm-up, no
`OPTIMIZE` (background merges as they come):

| Query | p50 ms | p99 ms |
| --- | --- | --- |
| Runs list: root runs of the last 24 h, newest 50, with feedback stats | 46.5 | 51.6 |
| Runs list, second page (cursor) | 49.3 | 64.7 |
| Filtered list: `llm` runs slower than 1.5 s, last 24 h | 73.6 | 83.8 |
| Full-text search "refund", last 24 h | 69.9 | 81.4 |
| Full-text search "refund", last 7 days | 80.2 | 137.3 |
| Trace tree load (4 runs) | 9.4 | 11.1 |
| Run detail by id, with the trace id | 21.6 | 25.4 |
| Run detail by id, without the trace id | 24.5 | 27.1 |
| Project stats: 7 days in 1 h buckets (169 buckets) | 383.9 | 441.0 |
| Threads: last 24 h, most recent 50 | 168.5 | 210.6 |

## Decisions and findings

- **Client-side group commit, not `async_insert`.** The writer matches or
  beats `async_insert` at every load above a few dozen producers, with a
  lower and steadier p99, and it is the only option that also gives the
  raw archive its batching ([architecture 6.6](architecture.md#66-raw-event-archive-and-replay)):
  a request is acknowledged when both its archive segment and its
  ClickHouse insert are stored, which needs batching orrery controls.
  `async_insert` would also hide the batch size from orrery's backpressure
  and make throughput depend on a server-wide adaptive timer. One insert
  per request collapses under load (two new parts per request).
- **The price is latency at low load:** with few producers a write waits up
  to the 250 ms flush interval (p50 344 ms at 64 producers). SDKs send from
  background threads, so this is not user-visible; a lower
  `ORRERY_WRITER_FLUSH_INTERVAL_MS` trades parts for latency.
- **Late materialization of list pages.** Selecting a page's keys with only
  the columns its filter and order need, then merging the list columns for
  those keys alone, cut the runs list from 134 to 46 ms (p50) and its second
  page from 345 to 49 ms; merging every preview of a day of runs read
  about 300 MB per page. Threads take their turns' ids from the thread
  aggregate for the same reason (207 to 165 ms).
- **Stats and status merge `error_preview`.** The derived status needs the
  merged error preview, so 7-day stats merge every preview of 500,000 runs
  (384 ms). A `has_error` simple aggregate column (`max(isNotNull(error))`,
  exact because an error is never cleared) or the settled-runs table and
  rollups of [architecture open question 7](architecture.md#17-open-questions)
  would remove that cost; both need a migration and a replay plan, so they
  are left for the schema review the open question calls for.
