# Benchmarks

Measurements of the trace storage layer (`crates/orrery-storage`) against a
real ClickHouse, of LangSmith ingest over HTTP
([below](#langsmith-ingest-over-http)), of OTLP ingest
([below](#otlp-ingest-over-http-and-grpc)), of the query API over HTTP
([below](#query-api-over-http)), of cost computation at ingest
([below](#cost-computation-at-ingest)), of token and cost rollups
([below](#token-and-cost-rollups)), of feedback reads
([below](#feedback)), of dataset and example reads
([below](#datasets-and-examples)), of experiment lists and
comparisons ([below](#experiments)) and of the job queue
([below](#job-queue)). They are a baseline for the physical
layout of [data model 5.6](contracts/data-model.md#56-implementation-in-clickhouse)
and the write path of [architecture 5.1](architecture.md#51-langsmith-sdk-ingest),
not a promise for other hardware: rerun them after changing the schema, the
writer, ingest or the queries, and update this page with the date and the
machine.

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
too-many-parts limit), 100 events per request. Every strategy but the
`async_insert` one inserts with `async_insert = 0`: ClickHouse 26.8
enables `async_insert` (with `wait_for_async_insert`) by default, and an
earlier run of this table, before orrery set it, had all three strategies
go through the server's async-insert buffer (inserts of one row took
184 to 191 ms at p50, the buffer's adaptive timeout).

| Producers | Strategy | Events/s | Request p50 ms | Request p99 ms | Failed requests |
| --- | --- | --- | --- | --- | --- |
| 64 | group-commit writer | 18,286 | 330 | 350 | 0 |
| 64 | ClickHouse `async_insert` (`wait_for_async_insert=1`) | 21,097 | 280 | 390 | 0 |
| 64 | one `INSERT` per request | 27,475 | 192 | 309 | 0 |
| 512 | group-commit writer | 160,777 | 193 | 360 | 0 |
| 512 | ClickHouse `async_insert` | 81,430 | 360 | 876 | 0 |
| 512 | one `INSERT` per request | 23,957 | 1,531 | 1,640 | 0 |
| 2,048 | group-commit writer | 283,481 | 413 | 617 | 0 |
| 2,048 | ClickHouse `async_insert` | 124,763 | 496 | 1,110 | 76 |
| 2,048 | one `INSERT` per request | 4,644 | 3,951 | 4,018 | 1,093 |

The failed requests were refused by ClickHouse with
`TOO_MANY_SIMULTANEOUS_QUERIES` (more than 1,000 queries at once): only the
group-commit writer bounds the inserts it runs (8). Across repeated runs
the group-commit writer's throughput varied by under 10 %, while
`async_insert` at 2,048 producers has measured from 26,000 to 124,000
events/s (its flush is adaptive and server-wide).

### Single-operation writes

20,000 one-event writes, every one urgent as single operations are
(`POST /runs`, `PATCH /runs/{id}`, one-span OTLP exports): it closes its
group at once, with every write queued behind it, and a closed group keeps
taking queued writes while it waits for an insert slot.

| Producers | Events/s | Request p50 ms | Request p99 ms |
| --- | --- | --- | --- |
| 64 | 1,842 | 34 | 57 |
| 256 | 8,392 | 27 | 53 |

Before urgent writes shared groups, each was its own insert: through
HTTP, single operations topped out at about 134 requests/s whatever the
number of clients (below).

### Ingest through the group-commit writer

1,000,000 events (500,000 runs, 125,000 traces) from 2,048 producers in
3.03 s: **329,823 events/s**, request latency p50 522 ms, p99 723 ms, 33
active parts in `run_events` and `runs` right after ingest (217,603
events/s, p50 738 ms, p99 1,015 ms while inserts went through the
server's async-insert buffer).

Insert concurrency is the main writer knob once producers saturate it (same
workload, measured with the async-insert buffer): 4 inserts at once reached
146,000 events/s, 8 reached 224,000 and 16 reached 300,000, with more parts
per second. Row validation (`RowBinaryWithNamesAndTypes`) costs about 4 %,
so it stays on.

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

- **Client-side group commit, not `async_insert`.** The writer beats
  `async_insert` at every load above a few dozen producers (twice its
  throughput at 512 and 2,048 producers, with a lower and steadier p99,
  and no refused inserts), and it is the only option that also gives the
  raw archive its batching ([architecture 6.6](architecture.md#66-raw-event-archive-and-replay)):
  a request is acknowledged when both its archive segment and its
  ClickHouse insert are stored, which needs batching orrery controls.
  `async_insert` would also hide the batch size from orrery's backpressure
  and make throughput depend on a server-wide adaptive timer. One insert
  per request collapses under load (two new parts per request, and more
  concurrent queries than ClickHouse accepts). orrery sets
  `async_insert = 0` on its connections, so its group commits are not
  buffered a second time by the server's default `async_insert = 1`.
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
- **Merge-on-read aggregates are bounded in memory.** Statistics merge
  every run of their range; over the 500,000 runs above, the 7-day stats
  used 1.84 GiB of ClickHouse memory per request (210 ms), so a dozen at
  once could exhaust the server for every tenant. They now aggregate in
  sort-key order (`optimize_aggregation_in_order`): 398 MiB, at 344 ms.
  Every query of orrery is also capped at
  `ORRERY_CLICKHOUSE_MAX_QUERY_MEMORY_BYTES` (grouping spills to disk past
  half of it), and a process runs at most `ORRERY_CLICKHOUSE_HEAVY_READS`
  heavy reads at once (run queries, changed runs, statistics, totals,
  feedback statistics, threads and experiment reads). Rollups
  ([architecture open question 7](architecture.md#17-open-questions))
  remain the long-term fix.
- **Stats and status merge `error_preview`.** The derived status needs the
  merged error preview, so 7-day stats merge every preview of 500,000 runs
  (384 ms). Migration 0007 derives status and `is_root` from exact
  `has_error`, `has_end` and `has_parent` flags instead
  ([below](#query-api-over-http)); the settled-runs table and rollups of
  [architecture open question 7](architecture.md#17-open-questions) remain
  the larger step.

## LangSmith ingest over HTTP

### How to run

```sh
just dev-up
cargo bench -p orrery-api --bench ingest
```

The benchmark ([`benches/ingest.rs`](../crates/orrery-api/benches/ingest.rs))
serves orrery's router on a local TCP port and sends
`POST /langsmith/runs/multipart` requests through the whole production
path: API key authentication, zstd decoding, streaming multipart parsing,
project resolution, payload offload, and the archive's and the trace
store's group commits with their default tuning (250 ms, 8 MiB, 8 at
once). It creates fresh `orrery_it_<uuid>` databases and drops them at the
end. Settings: `ORRERY_BENCH_CONCURRENCY` (`1,16,64`; the runs below used
`1,16,64,256`), `ORRERY_BENCH_REQUESTS` (30 per client),
`ORRERY_BENCH_SERVER_THREADS` (8), `ORRERY_BENCH_CLIENT_THREADS` (4),
`ORRERY_BENCH_BLOB` (`file`, or `memory`).

### Workload

Requests built like the Python SDK's zstd multipart batches: each trace is
a `chain` root and an `llm` child, every run sent as a `post` part (with
`inputs` and `extra` parts) and a `patch` part (with `outputs` and
`usage_metadata`, and since 1b739e2 `extra` again, as the SDKs send it;
the results below predate that), all in one project. **Small** requests carry 25 traces
(100 operations, the SDK's `size_limit`) with about 0.5 KB of text in each
inputs and outputs (about 15 KB per request decoded, 1.5 KB after zstd).
**Large** requests carry 5 traces (20 operations) with 60 KiB (inline) or
70 KiB (offloaded, [data model 8.1](contracts/data-model.md#81-offload-rule))
of text in each inputs and outputs. Clients are concurrent tasks that each
send one request and wait for its 202, as the SDK's background senders do
(Python uses up to 16 per client), on a runtime separate from the
server's; client and server share the machine.

### Environment (2026-10-28)

Same machine, containers and ClickHouse as above (Apple M4 Max, OrbStack VM
with 16 CPUs, ClickHouse 26.8.36.3), Postgres 18 from the compose file, the
blob store on the Mac's APFS SSD (`file://` in a temporary directory) unless
noted, 8 server and 4 client worker threads, `bench` profile.

### Results

Two runs; their throughput differed by under 3 %. The second:

| Workload | Clients | Ops/request | Requests | Requests/s | Ops/s | Decoded MB/s | Sent MB/s | p50 ms | p99 ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| small | 1 | 100 | 30 | 3 | 348 | 0.5 | 0.1 | 289 | 346 |
| small | 16 | 100 | 480 | 52 | 5,246 | 7.7 | 0.8 | 307 | 321 |
| small | 64 | 100 | 1,920 | 169 | 16,945 | 24.7 | 2.6 | 380 | 407 |
| small | 256 | 100 | 7,680 | 729 | 72,946 | 106.4 | 11.3 | 335 | 547 |
| large, 60 KiB (inline) | 16 | 20 | 480 | 58 | 1,169 | 72.9 | 14.0 | 269 | 381 |
| large, 70 KiB (offloaded) | 16 | 20 | 480 | 7 | 147 | 10.7 | 2.1 | 2,216 | 3,356 |
| large, 70 KiB, blob store in memory | 16 | 20 | 480 | 52 | 1,042 | 75.7 | 14.6 | 309 | 325 |

Single operations (`POST /runs` with a create of 0.5 KB inputs, no
compression), measured after inserts stopped going through ClickHouse's
async-insert buffer, before and after urgent writes started sharing
groups ([above](#single-operation-writes)):

| Workload | Clients | Requests | Requests/s | p50 ms | p99 ms |
| --- | --- | --- | --- | --- | --- |
| single, one insert and one segment each | 64 | 1,920 | 134 | 447 | 939 |
| single, one insert and one segment each | 256 | 7,680 | 133 | 1,887 | 3,153 |
| single, sharing groups | 64 | 1,920 | 997 | 62 | 91 |
| single, sharing groups | 256 | 7,680 | 1,374 | 176 | 412 |

The first run measured 74,771 operations/s at 256 clients (p50 335 ms, p99
549 ms) and 145 operations/s for offloaded payloads on the file store. A
third run with 1,024 clients (8 requests each, 819,200 operations) reached
**179,060 operations/s** (261 MB/s decoded, p50 531 ms, p99 918 ms), close
to the trace store writer's own ceiling measured above.

### Findings

- **A request waits for the group commits.** At low load a request is
  acknowledged after the 250 ms flush interval of the archive and the
  trace store (which run concurrently), so one client gets about 3
  requests/s; throughput grows with concurrency at a steady latency
  (73,000 operations/s from 256 clients at p50 335 ms, 179,000 from 1,024
  at p50 531 ms). The SDKs send from
  background threads, so the latency is not user-visible; a lower
  `ORRERY_WRITER_FLUSH_INTERVAL_MS` trades parts and segments for it.
- **Offloading to the local filesystem is bound by `fsync`.** Every
  offloaded payload is its own blob, and the `file://` store makes each
  write durable before it returns; on macOS that is `F_FULLFSYNC`, which
  flushes the drive's cache and serializes at the device, so 9,600
  offloaded payloads took 65 s (about 150 blobs/s) while the same requests
  with an in-memory store ran at the inline rate. The cost is the
  durability guarantee of local mode, not ingest's: Linux's `fsync` and S3
  are far cheaper per object, and payloads over 64 KiB are a small share
  of runs. Batching the offloads of a group commit into fewer objects
  would remove it, at the cost of the per-field key layout of
  [data model 8.3](contracts/data-model.md#83-blob-key-layout).
- **Inline payloads up to the threshold are cheap.** At 60 KiB per field,
  16 clients ingest 73 MB/s of decoded JSON at the small requests' latency.
- **Single operations do not wait, and share inserts.** `POST /runs` and
  `PATCH /runs/{id}` (what the SDKs send without auto-batching, from the
  traced code itself) close both group commits at once, so they are not
  held for the 250 ms interval. They used to close them alone, one
  ClickHouse insert and one archive segment per request, which capped
  them at about 134 requests/s however many clients sent (and at about
  40 while inserts also went through ClickHouse's async-insert buffer).
  Taking the writes queued behind them, and collecting while a group
  waits for an insert slot, lifts that to 997 requests/s from 64 clients
  and 1,374 from 256, at p50 62 and 176 ms.

## OTLP ingest over HTTP and gRPC

### How to run

```sh
just dev-up
cargo bench -p orrery-api --bench otlp
```

The benchmark ([`benches/otlp.rs`](../crates/orrery-api/benches/otlp.rs))
serves orrery's router and its OTLP/gRPC service on local TCP ports and
sends exports through the whole production path: API key authentication,
gzip decoding, protobuf decoding, normalization of the spans' attributes
([data model 4.1](contracts/data-model.md#41-fields)), project
resolution, and the archive's and the trace store's group commits with
their default tuning. It creates fresh `orrery_it_<uuid>` databases and
drops them at the end. Settings: `ORRERY_BENCH_CONCURRENCY` (`1,16,64`;
the runs below used `1,16,64,256`), `ORRERY_BENCH_REQUESTS` (20 exports
per client), `ORRERY_BENCH_SERVER_THREADS` (8),
`ORRERY_BENCH_CLIENT_THREADS` (4).

### Workload

Exports of 512 spans (the batch span processor's
`max_export_batch_size`), gzip-compressed like the OpenTelemetry
exporters send them: 256 traces of an `invoke_agent` root and a `chat`
child carrying GenAI attributes (model, provider, tokens, request
parameters) and about 0.5 KB of message text in each of
`gen_ai.input.messages` and `gen_ai.output.messages`; about 450 KB of
protobuf per export, 85 KB after gzip. Clients are concurrent tasks that
each send one export and wait for its answer, as a batch span processor
does; over gRPC they share HTTP/2 connections. Client and server share
the machine.

### Environment (2026-10-28)

Same machine, containers, ClickHouse and Postgres as the LangSmith ingest
runs above, 8 server and 4 client worker threads, `bench` profile.

### Results

Two runs; their throughput differed by under 3 %. The second:

| Transport | Clients | Exports | Exports/s | Spans/s | Message MB/s | Sent MB/s | p50 ms | p99 ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| OTLP/HTTP protobuf | 1 | 20 | 3.3 | 1,708 | 1.5 | 0.3 | 301 | 370 |
| OTLP/HTTP protobuf | 16 | 320 | 51.5 | 26,359 | 23.0 | 4.4 | 333 | 375 |
| OTLP/HTTP protobuf | 64 | 1,280 | 207.5 | 106,241 | 92.9 | 17.6 | 275 | 474 |
| OTLP/HTTP protobuf | 256 | 5,120 | 258.4 | 132,314 | 115.7 | 21.9 | 961 | 1,126 |
| OTLP/gRPC | 1 | 20 | 3.6 | 1,829 | 1.6 | 0.3 | 277 | 324 |
| OTLP/gRPC | 16 | 320 | 49.2 | 25,207 | 22.0 | 4.2 | 347 | 422 |
| OTLP/gRPC | 64 | 1,280 | 208.9 | 106,940 | 93.5 | 17.7 | 273 | 440 |
| OTLP/gRPC | 256 | 5,120 | 254.8 | 130,439 | 114.1 | 21.6 | 980 | 1,269 |

### Findings

- **Both transports cost the same.** gRPC and HTTP share everything after
  the frame, and their numbers match within the noise; the throughput is
  set by the pipeline behind them.
- **Exports wait for the group commits**, as LangSmith batches do: one
  client gets about 3 exports/s at the 250 ms flush interval, and
  throughput grows with clients at a steady latency up to about 105,000
  spans/s (64 clients); at 256 clients ingest saturates near 131,000
  spans/s and latency grows instead.
- **An OTLP event is about twice as wide as a LangSmith one.** Measured on
  the stored rows: a `chat` span's `attributes` column averages 1.6 KB
  against 0.6 KB each for `inputs` and `outputs`, because the raw
  attributes repeat the message text the mapping put in the payloads
  (escaped as JSON in a string) and every span repeats its resource's
  attributes; about 2 KB per event uncompressed, 0.5 KB compressed. The
  writer's 8 MiB groups therefore hold fewer events, which likely explains
  most of the gap to the LangSmith ceiling (179,000 operations/s; not
  profiled further).
  **Open question:** leaving out of `attributes` the values a payload
  field holds verbatim (with a marker), and storing resource attributes
  once per request, which would bring OTLP events close to LangSmith's
  width; the raw archive keeps every value either way.

### Single-span exports (2026-10-29)

An SDK's simple span processor (and some agent frameworks) export each
span as it ends: one request per span. `ORRERY_BENCH_SINGLE_SPAN=1` makes
every export one `chat` span (with its attributes and messages, 1.6 KB of
protobuf):

```sh
ORRERY_BENCH_SINGLE_SPAN=1 ORRERY_BENCH_CONCURRENCY=1,16,64,256 \
  ORRERY_BENCH_REQUESTS=50 cargo bench -p orrery-api --bench otlp
```

One run, on the machine above while it was shared with other work (load
average 6 to 11):

| Transport | Clients | Exports | Spans/s | p50 ms | p99 ms |
| --- | --- | --- | --- | --- | --- |
| OTLP/HTTP protobuf | 1 | 50 | 92 | 10.5 | 36.1 |
| OTLP/HTTP protobuf | 16 | 800 | 321 | 49.5 | 81.4 |
| OTLP/HTTP protobuf | 64 | 3,200 | 688 | 89.5 | 175.7 |
| OTLP/HTTP protobuf | 256 | 12,800 | 2,435 | 84.5 | 520.0 |
| OTLP/gRPC | 1 | 50 | 94 | 10.7 | 14.0 |
| OTLP/gRPC | 16 | 800 | 305 | 51.6 | 85.3 |
| OTLP/gRPC | 64 | 3,200 | 775 | 69.6 | 177.1 |
| OTLP/gRPC | 256 | 12,800 | 2,860 | 71.1 | 513.3 |

- **A request costs about 10 ms alone and is acknowledged after its
  group commits**, so throughput grows with concurrent exporters (about
  2,400 to 2,900 spans/s at 256) while each waits 50 to 90 ms. One span
  per request is 50 times slower per span than 512-span batches; the
  batch span processor, which every SDK defaults to, is the setting to
  recommend, and nothing in orrery needs to change for single-span
  exporters at these rates.

## Query API over HTTP

### How to run

```sh
just dev-up
cargo bench -p orrery-api --bench query
```

The benchmark ([`benches/query.rs`](../crates/orrery-api/benches/query.rs))
loads the storage benchmark's workload (the same generator, now
`orrery_storage::testing::workload`: 1,000,000 events, 500,000 runs,
125,000 traces over 7 days in one project) through the trace store's
group-commit writer from 256 producers, serves orrery's router on a local
TCP port and sends each query 50 times after one warm-up, one request at a
time over a kept-alive HTTP/1.1 connection with an API key. Latencies are
of the whole exchange: authentication, the ClickHouse and Postgres
queries, JSON encoding and the body transfer. It creates fresh
`orrery_it_<uuid>` databases and drops them at the end
(`ORRERY_BENCH_KEEP=1` keeps them for profiling). Settings:
`ORRERY_BENCH_EVENTS`, `ORRERY_BENCH_WRITERS`, `ORRERY_BENCH_ITERATIONS`,
`ORRERY_BENCH_SERVER_THREADS` (8).

### Environment (2026-10-28)

Same machine, containers, ClickHouse 26.8.36.3 and Postgres as above, 8
server threads and a 2-thread client runtime, `bench` profile, measured
right after the load (background merges still running, as in the storage
benchmark).

### Results

Before: the API as first built, on schema 0006. After: migration 0007
(run flags), stats in one pass and thread previews merged for the page
alone. Two runs after the changes differed by up to 15 % on the slowest
queries (stats 276 and 242 ms p50); the second is shown.

| Query (`/api/v1` unless noted) | Before p50 ms | Before p99 ms | After p50 ms | After p99 ms |
| --- | --- | --- | --- | --- |
| Runs list: root runs, last 24 h, newest 50, with feedback stats | 39.9 | 45.6 | 32.4 | 40.8 |
| Runs list, second page (cursor) | 40.5 | 48.5 | 34.7 | 40.7 |
| Filtered list: llm runs slower than 1.5 s, last 24 h | 56.7 | 61.2 | 52.5 | 56.6 |
| Filtered list: metadata `user` = `user-7`, last 7 days | 143.1 | 160.3 | 159.7 | 190.5 |
| Full-text search "refund", last 24 h | 55.1 | 72.2 | 51.1 | 59.1 |
| Full-text search "refund", last 7 days | 65.6 | 76.6 | 60.8 | 72.1 |
| Trace tree (4 runs) | 7.9 | 9.2 | 8.2 | 9.5 |
| Run detail with the trace id | 20.8 | 22.0 | 21.6 | 22.7 |
| Run detail without the trace id | 23.7 | 27.6 | 23.6 | 29.3 |
| Project stats: 7 days in 1 h buckets (169 buckets) | 394.1 | 450.0 | 241.5 | 265.5 |
| Threads: last 24 h, most recent 50 | 117.5 | 158.9 | 66.1 | 75.7 |
| Projects list (with last run start) | 4.9 | 7.2 | 4.9 | 6.5 |
| LangSmith `POST /runs/query`: root runs, newest 100, full runs | 125.3 | 150.8 | 107.3 | 175.5 |
| LangSmith `GET /runs/{id}` | 23.9 | 25.7 | 23.8 | 26.2 |

### Findings and decisions

- **HTTP is not the cost.** The storage benchmark's runs of the same
  queries (above, on another load of the same data) are of the same
  magnitude; the cost is the merge on read.
- **Where the time goes.** Every list, filter and aggregate merges the
  argMaxIf states of the runs in its range, and each state carries its
  merge key (34 bytes) next to the value: the 7-day stats read 652 MB
  (uncompressed) and used 2 GB of memory for 500,000 runs before the
  changes. Reading fewer states is what pays.
- **Run flags (migration 0007).** `status` and `is_root` only test
  whether `error`, `end_time` and `parent_run_id` are set, which is
  exact as `max()` of a per-row flag because nulls never overwrite
  values. The flags replace three argMaxIf merges in every status and
  root-only test (counting failed runs over 7 days: 60 to 14 ms; a
  root-only page's key selection: 21 to 9 ms). The columns' DEFAULT
  expressions fill inserted rows and old parts, so neither the insert path
  nor a replay changes.
- **Stats in one pass.** Buckets and totals were two queries merging the
  same runs at once; grouping sets do it once (394 to 242-276 ms).
- **Thread previews for the page.** The threads aggregate merged the
  previews of every root run of the range; it now keeps the first and
  last turns' ids and merges their previews for the page alone (117 to
  66 ms).
- **Not justified: projections, skip indexes, PREWHERE.** PREWHERE is
  already applied: the conditions on the sort key reach `runs` through
  the views as a PREWHERE that the primary key prunes (`EXPLAIN
  indexes=1`). Filters on merged values (status, latency, metadata) can
  only be evaluated after the merge, so neither a skip index nor a
  projection on the raw rows of `runs` can prune by them, and a
  projection grouping per hour would aggregate partial rows of runs, not
  runs. The metadata filter (about 150 ms over 7 days, variance included)
  is bound by merging the metadata maps of 500,000 runs; a superset
  prefilter from `run_events` would read every event of the range's
  traces and cannot prune either (each granule holds many users).
- **What is left.** Stats over a week remain about 250 ms, because
  latency, run type, tokens and cost still need their merged values.
  The settled-runs table and per-minute rollups of
  [architecture open question 7](architecture.md#17-open-questions), or a
  narrower merge key for the argMaxIf states (which needs a new table and
  an in-ClickHouse replay from `run_events`), are the next steps; both
  change the physical schema beyond an added column.

### Traces without a root (2026-11-07)

The workload above with `ORRERY_BENCH_ROOTLESS_PERCENT` of its traces delivered
without their root runs ([data model 5.7](contracts/data-model.md#57-traces-without-a-root)),
measured to gate [ADR 0031](adr/0031-traces-without-a-root.md). AWS arm64 server,
16 vCPU, shared with other jobs (load average 5 to 17), 1,000,000 events, 20
iterations each after one warm-up, 20 s settle.

| Query, p50 / p99 ms | All rooted | 10 % rootless | All rootless |
| --- | --- | --- | --- |
| Traces query: last 24 h, newest 50 | 152.9 / 160.7 | 138.1 / 149.6 | 144.7 / 162.5 |
| Traces query, second page | 150.3 / 160.9 | 133.3 / 139.4 | 134.4 / 139.4 |
| Traces query: rootless traces, last 24 h, newest 50 | 47.4 / 51.0 | 170.5 / 177.4 | 156.2 / 177.6 |
| Traces query: holding an error run, last 7 days, newest 50 | 225.9 / 240.4 | 242.5 / 250.5 | 71.1 / 82.5 |
| Project stats: 7 days in 1 h buckets | 942.4 / 1,078.0 | 2,260.9 / 2,677.3 | 1,054.1 / 1,249.6 |
| Threads: last 24 h, most recent 50 | 292.6 / 310.3 | 926.7 / 997.3 | 486.0 / 526.2 |

These numbers do not compare with the 2026-10-28 tables, and only loosely with
each other: the same build read project stats at 2,142 ms and 942 ms in two runs
of the all-rooted workload, and the traces query at 198.0 ms and 152.9 ms.

- **The gate passed, so no stored trace index.** The proposed budget was a rooted
  traces query within twice the Threads row (337 ms) and an all-rootless one
  within twice the Stats row (768 ms). The worst traces-query p50 in the table
  are the error filter's 225.9 ms all rooted and 242.5 ms at 10 % rootless, and
  the rootless filter's 156.2 ms all rootless, on a slower machine than those
  rows. The list rows alone read at most 198.0 ms (the earlier run above) and
  144.7 ms.
- **The unfiltered traces query does not grow with rootless traces**: it reads a
  page's traces whole, not the range's. A query for rootless traces does: it
  merges the range to find traces without a root row, then reads them, so it
  went from 47.4 ms with none to 170.5 ms at 10 %.
- **Threads pay for finding rootless turns.** On the all-rooted workload, in two
  runs back to back, skipping that read took Threads from 292.6 ms to 207.9 ms,
  and left project stats within noise (942.4 ms against 991.0 ms). At 10 %
  rootless Threads take about three times as long as all rooted, since every
  thread with a rootless turn is read by name.
- **Run queries.** The SQL of `/runs/query` did not change. No controlled
  before-and-after was measured: the root-runs list read 243.3, 204.6 and
  189.5 ms in three all-rooted runs of this build.

A rerun after the review fixes of the same day, which order a thread's turns by
`UUIDToNum`, keep id lists within one ClickHouse parameter and read a trace with
two rows of one run, added thread detail, which the gate had not measured. Same
workload and settings, load average 15 to 23:

| Query, p50 / p99 ms | All rooted | 10 % rootless | All rootless |
| --- | --- | --- | --- |
| Traces query: last 24 h, newest 50 | 156.6 / 202.8 | 142.6 / 230.0 | 184.0 / 290.3 |
| Traces query, second page | 152.3 / 163.2 | 155.5 / 195.6 | 162.6 / 229.3 |
| Traces query: rootless traces, last 24 h, newest 50 | 39.1 / 44.0 | 190.4 / 240.4 | 184.7 / 215.8 |
| Traces query: holding an error run, last 7 days, newest 50 | 235.2 / 262.4 | 322.8 / 366.8 | 76.7 / 115.1 |
| Project stats: 7 days in 1 h buckets | 1,262.4 / 1,527.6 | 2,864.1 / 2,959.3 | 1,396.1 / 1,777.7 |
| Threads: last 24 h, most recent 50 | 338.7 / 408.7 | 799.1 / 840.0 | 610.1 / 743.5 |
| Thread detail: the most recent thread | 411.2 / 437.1 | 682.9 / 717.7 | 620.5 / 722.3 |

Every traces-query p50 stays inside the budget, the error filter at 10 % rootless
by 14 ms on a busier machine. Thread detail has no budget. The workload's threads
average 16 turns, so that row says nothing of a long thread, and its 2,000 short
thread ids fit one parameter, so no list here splits across queries. Apart from
this workload, on a debug build with a load average near 16, a list of 20,000
rootless threads with UUID ids took 1.2 s, and one of 100,000 passed the 3 s read
deadline (503): a thread list's cost follows the rootless threads of its range.

## Run order

Runs that tie sort by the bytes of their ids since the fix of RL-013
([data model 6](contracts/data-model.md#6-dotted_order)): `UUIDToNum(run_id)`
in the `ORDER BY`, cursor and `argMin` of those reads, not `run_id`. Those
reads sort merged rows either way, and a page is still bounded by `start_time`
through the primary key, so the key should cost next to nothing.

### Results (2026-11-07)

A 16-core arm64 AWS server shared with two other stacks and their builds:
load average 11 to 25 throughout, so absolute numbers run about four times
those above. Latencies of the query benchmark moved by up to 3 times between
runs of one binary on queries this change does not touch (project stats:
2,860, 2,767, 1,016 and 2,953 ms), so its before and after say nothing here.
Measured instead on one database of the query benchmark's workload (500,000
runs), the old and new SQL of each read interleaved 30 times, durations and
rows from `system.query_log`:

| Read | Old p50 ms | New p50 ms | Change | Rows read, both | Old MiB | New MiB |
| --- | --- | --- | --- | --- | --- | --- |
| Runs list, first page | 72.5 | 73.0 | +0.7 % | 86,816 | 20.7 | 20.7 |
| Runs list, cursor page | 68.0 | 69.0 | +1.5 % | 78,994 | 20.3 | 20.3 |
| Runs list by name | 140.0 | 130.0 | -7.1 % | 500,000 | 367.7 | 361.4 |
| Threads, first and last turn | 86.5 | 87.0 | +0.6 % | 80,871 | 41.3 | 41.5 |
| Trace tree | 24.0 | 18.0 | -25.0 % | 5,336 | 2.1 | 2.0 |
| Changed runs, a page of 500 | 282.5 | 259.0 | -8.3 % | 1,000,000 | 150.6 | 150.7 |

The same rows are read and the same memory is used, and no read got slower
beyond the spread of its own samples. A comparison of the experiments
benchmark, its `groupArraySorted` sorting by the key, went from 469.5 to
298.6 ms at p50 in a single before and after: the load, not an improvement. A
lookup of a trace of 50,000 runs took 215 ms in the old order and 210 ms in
the new one in ClickHouse (p50 of 8 and 14 reads, 83 and 86 MiB).

## Cost computation at ingest

### How to run

```sh
cargo bench -p orrery-core --bench pricing
just dev-up
cargo bench -p orrery-api --bench ingest
```

The pricing benchmark ([`benches/pricing.rs`](../crates/orrery-core/benches/pricing.rs))
builds a price book of 470 rows (the size of the seed rows plus an
OpenRouter import), then prices 1,000,000 llm events of 16 models with a
`cache_read` breakdown, which parses each event's usage details from
JSON. The ingest benchmark ([above](#langsmith-ingest-over-http)) now
repeats `extra` (with the model name) in its patches, as both SDKs do
(1b739e2), and gives its model a workspace price (d2ffb95), so every llm
end event is priced: 256,800 events per run of all scenarios.

### Results (2026-10-28)

Pricing one event: **327 to 338 ns** (three runs; the price book builds
in 7 to 12 ms). Ingest over HTTP, operations per second, before (1b739e2,
no price applies) and after (d2ffb95, every llm end event priced), runs
interleaved where marked:

| Clients | Before | After |
| --- | --- | --- |
| 16 | 5,211, 5,310 (interleaved); 5,434 | 5,231, 5,240 (interleaved); 5,163, 5,278 |
| 64 | 17,025, 17,017 (interleaved); 17,048 | 17,032, 16,881 (interleaved); 16,518, 16,393 |
| 256 | 89,981, 89,963; 90,346 | 89,372 |

The benchmark client gives up a run at 256 clients when a connection is
reset (macOS's default limits of the shared machine); three after runs and
one before run at 256 clients ended that way and are not counted.

### Findings

- **No measurable regression.** Interleaved runs differ by under 1 % at 16
  and 64 clients, and the 256-client runs by 0.7 %; two later after runs
  at 64 clients were 3 % lower, within the spread of the machine under the
  other runs' load. The microbenchmark bounds the work: at the measured
  peak of about 90,000 operations a second, a quarter of which are priced
  llm end events, pricing takes about 7 ms of CPU a second, under 1 % of
  one core.
- **Why it is cheap.** The book is in memory (no Postgres round trip), the
  rows are ordered once at load, and the rows matching a (workspace,
  provider, model) are memoized, so a lookup is a hash probe and a few
  time comparisons; most of the 0.33 µs is parsing the usage details for
  the breakdown, done only when the row has one.

## Token and cost rollups

### How to run

```sh
just dev-up
cargo bench -p orrery-api --bench query
```

The query benchmark ([above](#query-api-over-http)), with three probes for
the queries rollups change (d72ee81): root runs over a token total in the
last day and week, and every run sorted by total tokens.

### Results (2026-10-28)

Before: d72ee81, where a run's usage is its own (so root runs, which
report none in this workload, match no token filter). After: rollups as
built, every list page included.

| Query (`/api/v1` unless noted) | Before p50 ms | Before p99 ms | After p50 ms | After p99 ms |
| --- | --- | --- | --- | --- |
| Runs list: root runs, last 24 h, newest 50, with feedback stats | 44.5 | 57.3 | 59.3 | 68.8 |
| Runs list, second page (cursor) | 36.8 | 69.1 | 53.1 | 102.2 |
| Filtered list: llm runs slower than 1.5 s, last 24 h | 59.9 | 76.7 | 76.8 | 101.9 |
| Filtered list: metadata user = user-7, last 7 days | 153.7 | 174.5 | 164.2 | 213.9 |
| Full-text search "refund", last 24 h | 56.9 | 112.2 | 73.4 | 136.1 |
| Full-text search "refund", last 7 days | 67.6 | 73.4 | 84.0 | 93.5 |
| Filtered list: root runs over 1,500 total tokens, last 24 h | 32.0 | 36.6 | 90.1 | 117.1 |
| Filtered list: root runs over 1,500 total tokens, last 7 days | 56.9 | 63.1 | 136.5 | 160.8 |
| Sorted list: every run by total tokens, last 24 h | 80.5 | 87.2 | 273.9 | 290.2 |
| Trace tree (4 runs) | 12.0 | 14.7 | 11.2 | 13.7 |
| Run detail with the trace id | 28.1 | 30.7 | 34.1 | 37.9 |
| Run detail without the trace id | 31.9 | 64.5 | 35.7 | 39.6 |
| Project stats: 7 days in 1 h buckets | 343.0 | 359.6 | 340.1 | 431.6 |
| Threads: last 24 h, most recent 50 | 76.5 | 102.0 | 76.8 | 82.2 |
| Projects list (with last run start) | 5.2 | 6.2 | 5.0 | 8.8 |
| LangSmith runs query: root runs, newest 100, full runs | 115.4 | 121.3 | 155.0 | 218.9 |
| LangSmith read_run | 31.2 | 35.2 | 36.4 | 39.9 |

### Findings and decisions

- **Read-time aggregation over `run_events`, no new table.** Rollups are
  sums of merged values: an aggregate fed by a materialized view cannot
  sum events (a retried or repeated event would count twice), so any
  stored aggregate would still merge per run first. `run_events` is sorted
  by trace, so a trace's events are one key range; merging the usage of a
  day's 18,000 traces from it took 21 ms (1.1 million rows, 90 MiB).
- **Pages are summed in Rust.** A first version computed every rollup with
  one recursive ClickHouse query (parent chains, then sums), which
  evaluates the merged usage once per reference: list pages went from 44
  to 104 ms and the 24-hour root filter took 282 ms. Reading the page's
  traces' usage once and summing it with the reference rollup costs about
  15 ms per page (44 to 59 ms for root runs; every list, search and
  detail read pays the same), and the root filter compares trace totals
  from one aggregation: 90 ms for a day and 137 ms for a week, with
  results (before, roots matched nothing).
- **The recursive query stays for non-root filters and sorts** (274 ms for
  a day's runs sorted by tokens), which need every run's subtree; they
  are the rare case. A trace-keyed usage table (one row per run after
  merges, its columns only) would cut the page cost further, at the price
  of a second insert target for every event; it waits until a workload
  needs it.

## Feedback

### How to run

```sh
just dev-up
ORRERY_BENCH_SETTLE_SECS=90 cargo bench -p orrery-api --bench query
```

The query benchmark ([above](#query-api-over-http)) loads, after the
runs, four feedback entries on every run: 2,000,000 entries
(`ORRERY_BENCH_FEEDBACK`, 0 to 4 per run) with the keys `correctness`
(a boolean score), `helpfulness` (a score in [0, 1)), `verdict` (a
categorical value: good, bad or ugly) and `user_score` (1 to 5), filed
under their runs as the SDKs send them (with the run's project and start
time), from the 256 producers in requests of 500 entries.
`ORRERY_BENCH_SETTLE_SECS` waits before measuring until the load's
background merges are done.

Writing the feedback in the same requests as the runs made fewer, larger
inserts of the runs, which then merged into one part; reading one part,
the project stats ran on about 2 cores instead of 5 (686 against 317 ms,
the same CPU time and marks; `system.query_log`). The benchmark writes
feedback in requests of its own, as it arrives in practice.

### Results (2026-10-28)

Same machine and containers as above. Without feedback: the same
benchmark with `ORRERY_BENCH_FEEDBACK=0` (the feedback probes find
nothing). With: 2,000,000 entries in `feedback_v2`. Both after a 90 s
settle.

| Query (`/api/v1` unless noted) | Without p50 ms | Without p99 ms | With p50 ms | With p99 ms |
| --- | --- | --- | --- | --- |
| Runs list: root runs, last 24 h, newest 50, with feedback stats | 44.2 | 47.6 | 47.5 | 51.9 |
| Runs list, second page (cursor) | 45.9 | 55.1 | 48.3 | 55.6 |
| Run detail with the trace id | 28.6 | 31.4 | 27.8 | 30.6 |
| Project stats: 7 days in 1 h buckets (with feedback stats) | 324.6 | 343.7 | 335.5 | 350.1 |
| Threads: last 24 h, most recent 50 | 68.8 | 74.7 | 87.5 | 91.7 |
| Feedback filter: `helpfulness` below 0.1, last 24 h | 15.5 | 19.1 | 62.1 | 119.7 |
| Feedback filter: root runs with `verdict` "bad", last 7 days | 15.9 | 17.8 | 95.9 | 106.8 |
| Feedback filter: `correctness` true and `helpfulness` over 0.9, last 7 days | 16.9 | 18.6 | 123.5 | 133.3 |
| LangSmith `POST /runs/query`: `and(eq(feedback_key, "user_score"), gte(feedback_score, 5))`, root runs, newest 100, full runs | 16.4 | 19.5 | 188.7 | 232.8 |
| Feedback of a run (`GET /feedback?run_id=`) | 1.9 | 2.4 | 4.0 | 4.9 |
| Feedback of the project, newest 50 | 3.2 | 3.8 | 35.6 | 40.1 |
| LangSmith `GET /sessions/{id}?include_stats=true` (feedback stats over its history) | 313.9 | 332.6 | 329.4 | 400.5 |
| LangSmith `POST /runs/query`: root runs, newest 100, full runs | 146.4 | 156.4 | 147.1 | 212.6 |

The feedback filters return pages of 50 (100 for LangSmith); without
feedback they return nothing and only cost the query planning. The
LangSmith query reads the page's full runs (inputs and outputs), like the
unfiltered one below it.

### The sort key of `feedback_v2`

Migration 0008 replaced 0004's `feedback`, sorted by `(workspace_id,
run_id, id)`, with `feedback_v2`, sorted by `(workspace_id, project_id,
run_start_time, run_id, id)` ([data model 10](contracts/data-model.md#10-feedback)).
The layouts were compared with plain ClickHouse queries (`--time`, three
runs each) on 8.9 million synthetic feedback rows of one workspace (four
projects of 500,000 runs over 7 days, four keys per run, a tenth of the
rows rewritten, 3 to 13 parts):

| Query | Sorted by run (0004) | Sorted by project, start time (0008) | Sorted by project, key, start time |
| --- | --- | --- | --- |
| The run ids of a feedback filter (a key and a score), one project, last 24 h | 103-124 ms (183-205 ms over 41 unmerged parts) | 16-19 ms | 19-41 ms |
| The same over the last 7 days (the whole project) | 103-124 ms | 53-73 ms | 31-33 ms |
| Stats of a page of 50 runs (by run id, with their start times) | 27-29 ms | 7-14 ms | 22-35 ms |
| Stats of a project (2.3 million rows, by key and value) | 85-96 ms | 50-63 ms | |

- A feedback filter used to read the whole workspace's feedback: the
  sort key started with the run, so neither the project nor the time
  range of the run query pruned anything, and the cost grew with every
  project and every day of history. Filed like runs, a filter reads the
  feedback of the query's projects in its time range (plus a day each
  side, since a client's start time may differ slightly from the run's
  identity, and the few unfiled entries).
- Putting the key before the start time helped week-long filters on one
  key but slowed the stats of a page of runs, which read every key of the
  page's runs; pages are read far more often than week-long filters.
- **What is left.** A filter over a week still reads every entry of the
  week (about 2 million here) through `FINAL`: in the 7-day filters (95
  to 125 ms over HTTP), the ClickHouse query that selects the page takes
  about 73 ms and reads 3.3 million rows (`system.query_log`), feedback
  and the runs it merges together; a filter on the key alone over a week
  took 53-73 ms in the comparison above. The threads page pays about
  19 ms for the feedback of its turns. Moving unfiled feedback under its run once the run arrives
  (a background rewrite) is not built; such entries are found through
  their runs on every read until then.

## Datasets and examples

### How to run

```sh
just dev-up
cargo bench -p orrery-api --bench datasets
```

The benchmark ([`benches/datasets.rs`](../crates/orrery-api/benches/datasets.rs))
loads one dataset with 100,000 examples over 1,000 versions through the
metadata store's write path (`orrery_meta::Examples::write`): 100
versions of 1,000 creates, then 900 versions that each update the
metadata of 100 random examples (every tenth also deletes 10 and creates
10), 190,900 revisions in all. Inputs are a question and a short context
(about 120 bytes), outputs an answer, metadata two keys; splits are 70 %
`train`, 20 % `test` and 10 % `validation`, every 50th example also
`hard`. After a `VACUUM ANALYZE` it serves orrery's router on a local TCP
port and sends each read 50 times after one warm-up, one request at a
time over a kept-alive HTTP/1.1 connection with an API key (Postgres
queries, the read budget, JSON encoding and the transfer included), then
20 multipart creates of 100 examples, each a new version. Settings:
`ORRERY_BENCH_EXAMPLES`, `ORRERY_BENCH_VERSIONS`,
`ORRERY_BENCH_ITERATIONS`, `ORRERY_BENCH_SERVER_THREADS` (8),
`ORRERY_BENCH_KEEP=1`.

### Results (2026-10-28)

Same machine and containers as above, Postgres 18.6 with the compose
defaults. Before: migration 0008, each page selected with one query that
sorted the dataset's revisions valid at the version. After: migration
0009's indexes and two-step pages (below). Each column is the second of
two runs; the p50s of the first runs differed by up to 10 % before and
by up to 1.1 ms after.

| Query | Before p50 ms | Before p99 ms | After p50 ms | After p99 ms |
| --- | --- | --- | --- | --- |
| LangSmith `GET /examples`: latest version, first 100 | 34.2 | 40.0 | 1.4 | 3.1 |
| Latest, offset 50,000 | 65.4 | 91.3 | 5.1 | 6.5 |
| Latest, offset 99,900 | 71.9 | 81.8 | 9.7 | 11.1 |
| As of an early version (5 % of the examples), first 100 | 16.0 | 22.4 | 8.0 | 12.2 |
| As of the middle version, first 100 | 17.9 | 24.0 | 1.6 | 2.5 |
| As of the middle version, offset 50,000 | 50.1 | 52.4 | 8.2 | 10.0 |
| Split `validation` (10 %), latest | 20.5 | 24.6 | 1.3 | 1.6 |
| Split `hard` (2 %), as of the middle version | 14.6 | 18.0 | 2.1 | 2.6 |
| Metadata `{"bucket": 3}`, latest | 20.1 | 28.6 | 1.8 | 2.9 |
| `GET /examples/{id}` | 0.9 | 1.3 | 0.8 | 1.0 |
| `GET /datasets/{id}` (example count, experiments) | 0.5 | 1.3 | 0.5 | 1.3 |
| `GET /datasets/{id}/versions`, newest 100 | 0.6 | 0.9 | 0.6 | 1.0 |
| `/api/v1` examples, first page of 100 | 34.9 | 38.4 | 1.3 | 1.5 |
| `/api/v1` split `test` at version 500 | 13.3 | 16.0 | 1.4 | 1.5 |
| `/api/v1` dataset (counts and splits) | 0.6 | 1.2 | 0.4 | 0.6 |
| `/api/v1` page 500 of 100 (cursor) | 26.6 | 40.6 | 1.5 | 1.7 |
| Multipart create of 100 examples (a new version) | 5.9 | 18.8 | 6.9 | 126.4 |

The write's p99 is the slowest of 20 requests; it varies between runs
(25 and 47 ms in the first runs) and is not attributed to the indexes.
Loading the 1,000 versions took 11.7 s before and 12.7 s after (one
run before took 37 s on a busy machine).

### Findings and decisions

- **Where the time went.** Postgres read the whole dataset (a parallel
  sequential scan of 190,900 revisions) and sorted the 100,000 valid at
  the version for every page, however small (13 ms in SQL for the first
  page, 21 ms at offset 50,000); the rest is the 100 rows' decoding and
  JSON.
- **Migration 0009.** Two indexes in the list order, `(dataset_id,
  example_created_at DESC, example_id DESC)`: a partial one of the
  current revisions, which includes `version_from` and `splits`, for
  reads at the latest version, and a full one that also includes
  `version_to`, for reads as of an older version. Lists select a page's
  keys first (`WITH page AS (...)`) with an index-only scan, then its
  rows by primary key, so neither a sort nor skipped rows touch the table
  (`EXPLAIN`: `Index Only Scan`, `Heap Fetches: 0`). A split filter is
  checked in the index; a metadata filter reads the rows it tests.
- **Fresh datasets.** The benchmark measures after a `VACUUM ANALYZE`.
  Until autovacuum analyzes `example_revisions` again (after 10 % of the
  table changed), the planner estimates a dataset written since at one
  row. The rows of a page were first joined back with a condition on the
  dataset too, which let the planner serve that join from
  `example_revisions_dataset_idx` and read all of the dataset's revisions
  for every row of the page: 681 ms instead of 3.5 ms for a page of
  1,000 of a fresh 20,000-example dataset next to 300,000 analyzed
  revisions, so reading the whole dataset grew quadratically (a review
  measured 14.8 s instead of 0.6 s for 20,000 examples in offset pages
  of 100). The join now names the example and version only (an example
  never changes dataset), which only the primary key serves; a test of
  `orrery-meta` checks the plan of a fresh dataset.
- **What is left.** An offset still walks the index entries before it
  (10 ms at 99,900, linear), so a LangSmith `list_examples` over all of a
  100,000-example dataset in pages of 100 costs about 5 s of queries in
  total; the orrery API's cursors read every page at the same cost. A
  read as of an early version walks past the newer examples it does not
  hold (8 ms here with 95 % of them newer). Index-only scans need the
  visibility map that autovacuum keeps; right after a bulk write some
  pages read the table until it runs.
- **Writes.** Every write locks its dataset's row, so writes of one
  dataset are serialized; a version of 100 creates commits in about
  6 ms.

## Experiments

### How to run

```sh
just dev-up
cargo bench -p orrery-api --bench experiments
ORRERY_BENCH_FINAL_MERGE_ROWS=0 cargo bench -p orrery-api --bench experiments
```

The benchmark ([`benches/experiments.rs`](../crates/orrery-api/benches/experiments.rs))
loads one dataset of 10,000 examples (10 versions of 1,000 creates) and
5 experiments on it, as the SDK's `evaluate()` writes them: per
experiment, example and repetition (2), a `chain` root whose start and
end events both carry the reference example (as Python's post and patch
do), 300 to 3,300 ms long, 2 % failed, with an `llm` child (one event
with tokens and cost); two feedback entries per root (a code evaluator's
boolean, and a judge's score with its evaluator run) and one summary
score per experiment. That is 100,000 root runs, 200,000 runs, 300,000
events and 200,005 feedback rows, written through the storage writer in
6 s. Each experiment's runs start a day apart, an hour each. The router
serves on a local TCP port and each read is sent 50 times after one
warm-up, one at a time over a kept-alive connection with an API key.
Settings: `ORRERY_BENCH_EXAMPLES` (10,000), `ORRERY_BENCH_EXPERIMENTS`
(5), `ORRERY_BENCH_REPETITIONS` (2), `ORRERY_BENCH_ITERATIONS` (50),
`ORRERY_BENCH_SERVER_THREADS` (8), `ORRERY_BENCH_FINAL_MERGE_ROWS` (the
read limit below; 0 makes every read group in key order),
`ORRERY_BENCH_KEEP=1`.

### Results (2026-10-28)

Same machine and containers as above. "Grouped": every experiment read
merges `runs_merged` in key order (`optimize_aggregation_in_order`, as
project stats do), the first implementation, and what reads above the
row bound still do. "FINAL": the default, the reads merge `runs FINAL`
(below). One run of each; the first, grouped run of the benchmark gave
the same numbers within 2 % (321.6 ms p50 for the first page of 5).

| Query | Grouped p50 ms | Grouped p99 ms | FINAL p50 ms | FINAL p99 ms | Result |
| --- | --- | --- | --- | --- | --- |
| `GET /experiments?dataset_id=` (5 with aggregates) | 305.5 | 329.7 | 107.8 | 133.6 | 5 experiments |
| `GET /experiments/{id}` | 122.5 | 146.9 | 59.8 | 72.9 | 1 experiment |
| Compare 5: first page of 50 rows | 314.7 | 345.9 | 120.2 | 130.5 | 50 rows, 500 runs |
| Compare 5: middle page of 50 rows (cursor) | 314.9 | 338.5 | 117.2 | 135.1 | 50 rows, 500 runs |
| Compare 5: first page of 200 rows | 326.1 | 358.0 | 129.6 | 151.1 | 200 rows, 2,000 runs |
| Compare 5: 50 rows, one feedback key | 313.9 | 342.6 | 118.9 | 158.9 | 50 rows, 500 runs |
| Compare 2: first page of 50 rows | 151.1 | 181.4 | 85.5 | 107.5 | 50 rows, 200 runs |

The ClickHouse queries of a comparison (`system.query_log`, p50 over the
run; aggregates and page keys run concurrently, the page's reads by
trace after the keys):

| Query | Grouped p50 ms | Peak memory | FINAL p50 ms | Peak memory |
| --- | --- | --- | --- | --- |
| Run aggregates of the 5 experiments (200,000 runs) | 302 | 210 MiB | 109 | 669 MiB |
| Feedback of their counted roots (join of 200,000 entries) | 108 | 195 MiB | 51 | 131 MiB |
| Page keys (examples and their roots' keys) | 103 | 161 MiB | 46 | 129 MiB |
| The page's runs from `traces_runs` | 15 | 18 MiB | 22 | 18 MiB |
| The page's rollups from `run_events` | 11 | 17 MiB | 18 | 17 MiB |
| The page's feedback entries | 10 | 34 MiB | 17 | 44 MiB |
| Stored-row count choosing the merge | | | 4 | 8 MiB |

### Findings and decisions

- **Where the time goes.** Every experiment read merges the
  `argMaxIf` states of the experiments' runs, and the aggregates need
  eight per run (end time, reference example, run type, three token
  counts, cost; status and roots come from migration 0007's flags). A
  state's merge key is a five-element tuple, which ClickHouse keeps as a
  generic value: about 300 bytes and an allocation per state, so the
  merges are CPU-bound (500 ms of CPU over 15 threads for the grouped
  aggregates). The aggregates are the critical path of a comparison;
  the page itself (keys, then 500 runs, their rollups and feedback read
  by trace) costs 70 to 100 ms.
- **`FINAL` up to a bound.** `runs FINAL` merges the same states as
  `GROUP BY` (the engine's own merge of rows with one sort key; both
  paths are tested to give equal answers) but passes the many runs stored
  in one row through and needs no hash table: 2.5 to 3 times faster. It
  finalizes the states of the whole range at once, about 2.5 KiB per
  stored row for the aggregates (669 MiB here), while grouping in key
  order streams the runs (210 MiB here; project stats take 398 MiB over
  500,000 runs). A read therefore uses
  `FINAL` only up to `ReadLimits::final_merge_rows` stored rows (300,000,
  about 750 MiB), which a primary-key count (4 ms) decides; larger
  comparisons group in key order, at the grouped speed. No migration:
  neither a projection nor a skip index can select by the reference
  example, which is a merged state (a run's rows without it would be
  skipped), and a page's runs are read by trace anyway.
- **What is left.** The aggregates are recomputed for every page of a
  comparison. A cheaper merge key (the five fields packed into one
  `FixedString`, which `argMax` stores inline) would cut the cost of
  every merged read, project stats included; it changes the `runs` table
  of milestone 1 and is not done here. Comparisons beyond 300,000 stored
  rows cost about 1.5 ms per 1,000 runs.

## Replay

`orrery replay` of the development archive (1,641 records in 1,603
segments, from the end-to-end runs) into a fresh database took 24.6 s:
about 70 records a second, one at a time, each record its own insert. It
rebuilt the same 7,042 runs, with one event more than the original 7,464
(a repeated event, which changes no merged field; not traced further).
Parallel replay per workspace is a later optimization.

## Job queue

### How to run

```sh
just dev-up
cargo bench -p orrery-queue --bench queue
```

The benchmark ([`benches/queue.rs`](../crates/orrery-queue/benches/queue.rs))
runs workers as concurrent tasks of one process sharing one Postgres pool
of 10 connections (the default `ORRERY_DATABASE_MAX_CONNECTIONS`), as the
worker API of one `api` process does. Each worker leases one job at a
time (`max_jobs` 1) and completes it at once, so the numbers are the
queue's own cost per job (a lease and a completion, two transactions).
Each scenario gets a fresh `orrery_it_<uuid>` database, dropped at the
end. Settings: `ORRERY_BENCH_POOL` (10), `ORRERY_BENCH_THREADS` (8),
`ORRERY_BENCH_SCENARIOS` (`1,2,3,4,5`).

### Environment (2026-10-29)

The machine of the runs above, Postgres 18.6 (`postgres:18-alpine`, the
compose defaults), Rust 1.94.0, `bench` profile. The machine was shared
with other work during these runs (load average about 5), and the
throughput of repeated runs varied by up to 40 %; the shapes below held
in every run.

### Results

**Throughput**: 20,000 jobs over 16 workspaces.

| Workers | Seconds | Jobs/s | Lease p50 ms | Lease p99 ms | Complete p50 ms | Complete p99 ms | Empty leases while queued |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 8 | 14.8 | 1,350 | 2.9 | 9.1 | 2.0 | 5.4 | 0 |
| 32 | 12.2 | 1,634 | 9.2 | 22.0 | 8.2 | 20.8 | 0 |
| 128 | 15.1 | 1,327 | 39.3 | 369.9 | 37.8 | 429.2 | 0 |

Across four runs: 730 to 1,350 jobs/s with 8 workers, 950 to 1,830 with
32 and 990 to 1,630 with 128.

**Two-tenant fairness**: workspace A enqueues 5,000 jobs, then B 200;
32 workers. B's 200 jobs were done 0.31 s in, among the first 448
completions: B had 45 % of the completions while it had jobs (46 % in
another run; 50 % is an even split).

**Single-tenant backlog**: 10,000 jobs in one workspace.

| Workers | Jobs/s | Lease calls | Empty leases while queued | Lease p50 ms | Lease p99 ms |
| --- | --- | --- | --- | --- | --- |
| 32 | 986 | 10,000 | 0 | 12.4 | 43.3 |
| 128 | 1,177 | 10,000 | 0 | 38.6 | 71.8 |

**Rate-limited backlog**: workspace A holds 2,000 jobs limited to 120
requests a minute (one credential), B 2,000 unlimited jobs; 32 workers
long-poll 5 s and every job makes one LLM call's accounting (reserve,
report usage) before it completes, for 20 s. A got 160 jobs: the bucket's
120, then 2.0 a second, its refill rate. B's 2,000 were done after 2.6 s.
Workers made 2,274 lease calls (114 a second, 114 of them empty, nearly
all after B was done); lease p50 8 ms.

**Strict priority**: 8 workers; one workspace holds 100 backfill jobs and
an interactive backlog that a producer grows by 500 jobs every 100 ms or
so for 10 s (42,000 in all, faster than the workers drain them), another
workspace holds 100 backfill jobs. The first workspace's backfill jobs
waited until its last interactive job was leased (41 s, none in the first
10 s); the other workspace's were all done within 0.26 s.

### Findings and decisions

- **A throttled workspace held up the others** (found by this benchmark,
  fixed before the runs above). Leases took the first group's jobs and came
  back empty when its bucket was empty, and that group stayed first in the
  round-robin: every lease deferred one of its jobs, and B's 2,000
  unlimited jobs took the whole 20 s (206 done) behind A's 120/min
  backlog. Leases now fall through to the next group, move throttled
  groups to the back, and defer a throttled job's queued siblings on the
  same buckets with it (up to 500): B is done in under 3 s and A gets
  exactly its rate.
- **No empty leases while jobs are queued**, from 8 to 128 workers, in
  one workspace or many: only job rows are locked, with `SKIP LOCKED`, and
  the group rows are bumped with `SKIP LOCKED` too.
- **The pool is the limit.** Throughput stays at 1,000 to 1,800 jobs/s
  from 8 to 128 workers while latency grows with the workers: with 10
  connections, 128 workers queue for a connection (lease p50 39 ms, of
  which the transaction is a few). One `api` process's queue ceiling is
  far above what LLM-bound evaluation jobs need (a job takes seconds);
  a deployment with many worker processes adds `api` processes or
  connections.
- **Fairness across workspaces is close to even** (45 to 46 % for the
  smaller tenant against 50 %): the round-robin is by `last_leased_at`,
  read without locking, so concurrent leases sometimes pick the same
  group.
- **Strict priority starves within a workspace, by design**
  ([ADR 0004](adr/0004-postgres-for-metadata-and-the-job-queue.md), [architecture section 9](architecture.md#9-job-queue-rate-limiting-and-fairness)):
  a workspace whose interactive or online work never runs out never runs
  its backfills, while other workspaces' backfills are untouched. If that
  matters later, architecture section 9 weighs aging against weighted
  shares; either is a new ADR.

### Seeded retention horizon (2026-11-07)

Scenario 6 measures the gates of
[ADR 0033](adr/0033-compact-terminal-jobs-by-default.md) and runs only when
named:

```sh
ORRERY_BENCH_SCENARIOS=1,6 ORRERY_BENCH_HORIZON_JOBS=1000000 \
  ORRERY_BENCH_HORIZON_RECEIPTS=1000000 cargo bench -p orrery-queue --bench queue
```

It seeds terminal jobs finished 31 days ago over 16 workspaces through the
receipt trigger, and compacted receipts of one rule, then vacuums and reports
table sizes, the lease plans with the fresh jobs of the next run queued, a
32-worker lease run of those 20,000 jobs, the
compactor's drain for 60 s under a 32-worker lease load (its own pool of 4) and
alone, and `rule_stats` over the receipts. The gates are defined at 30M rows;
**these runs are at 1M and decide no gate.**

**Environment.** The AWS dev server (Linux arm64, 16 vCPU), shared with
mutation, fuzz and real-LLM runs: one-minute load average 6.6 to 16.5 during
the runs (11.9 at the start of 1M run 3 and 5.7 at its end, 3.8 before the
empty run 3). Postgres 18.6 (`postgres:18-alpine`, compose defaults), Rust 1.94.0,
`bench` profile. Scenario 1 on this host gave 461 to 1,087 jobs/s with 8
workers and 638 to 1,294 with 32 across two runs, against 730 to 1,350 and 950
to 1,830 on the machine of 2026-10-29.

| Seeded jobs / receipts | 32-worker leases: jobs/s, p50, p99 ms | Drain under load: rows/s (leases jobs/s, p99 ms) | Drain alone: rows/s | `rule_stats` p50 / p95 ms |
| --- | --- | --- | --- | --- |
| 0 / 0 | 712, 26.3, 44.8 | nothing to drain (1,400, 15.2) | nothing to drain | 0.5 / 1.2 |
| 0 / 0, run 3 (2026-11-08) | 693, 28.2, 45.0 | nothing to drain (1,338, 17.8) | nothing to drain | 0.5 / 1.1 |
| 1M / 1M, run 1 | 96, 53.5, 935.6 | 236 (288, 957.1) | 326 | 217.5 / 219.5 |
| 1M / 1M, run 2 | 99, 51.7, 931.4 | 338 (453, 881.2) | 484 | 215.9 / 217.9 |
| 1M / 1M, run 3 (2026-11-08) | 120, 50.1, 784.8 | 337 (819, 559.5) | 475 | 216.1 / 218.6 |

Sizes after `VACUUM ANALYZE`: `jobs` 867 MiB for 1M rows (about 909 bytes a
row with its indexes), `job_receipts` 492 MiB for 2M (258 bytes a receipt,
259 after the drain). All three 1M runs gave the same plans: the lease reads
use only the partial indexes on queued jobs (`jobs_run_after_idx`), so terminal
rows do not enter them, and `rule_stats` reads both branches by index-only scans
(`jobs_rule_status_idx`, `job_receipts_rule_stats_idx`).

What this shows, without deciding a gate:

- **G2 (leases).** The first lease run after seeding was about 6 to 7 times
  slower than the empty baseline, p99 17 to 21 times, in all three runs; the run that
  followed (under the drain) reached 288 to 819 jobs/s. Runs 1 and 2 took the
  lease plans before the lease run's jobs were queued, so the empty baseline
  recorded sequential scans of an empty table and the 1M runs a plan that
  decides nothing about their leases. Run 3 took them with the lease run's
  20,000 jobs queued (at 1M those inserts stay below the autoanalyze threshold,
  so the statistics are still the seeding's), the plans the run starts with: at 1M
  and on the empty table alike, both lease reads filter the queued jobs through
  `jobs_run_after_idx`, and no recorded plan reads `jobs_lease_idx`. So the
  slower first run at 1M is not a change of plan shape; its cause is not
  known. Earlier text here named statistics taken while no job was queued
  and a plan through `jobs_lease_idx` before the run; neither was recorded.
- **G3 (drain).** One job per transaction drains 236 to 338 rows/s under
  lease load and 326 to 484 alone, below twice the lease rate measured beside
  it. Read literally, G3 fails on this host; the set-based pass of ADR 0033
  is its remedy.
- **G4 (`rule_stats`).** The index-only read costs about 0.22 ms per
  thousand receipts; linearly, 30M receipts would take about 6.5 s, far above
  1 s, so the per-rule rollup of ADR 0033 is likely needed. Not measured at
  30M.
- **Not run: 30M rows.** At these sizes the gate needs about 27 GiB of jobs
  and 15 GiB of receipts on a volume with 67 GiB free that must keep 50 GiB
  free, and seeding runs at about 4,300 rows/s here (two hours for 30M). The
  default stays off ([ADR 0033](adr/0033-compact-terminal-jobs-by-default.md)).
- **Not built: the remedies and S-06.** ADR 0033 replaces the per-row
  transactions with a set-based pass if G3 fails, and adds a per-rule and
  per-experiment rollup if G4 fails. Neither is built: the gates are defined
  at 30M rows and none was run there, although G3 as worded names no row count
  and fails here when read literally. The S-06 soak driver (one day of
  retention, online rules, retries and cancels), which QUE-026 also closes on,
  is not in `python/tools/soak` either. The default's flip waits on the 30M
  runs of G2 and G4, on G3 passing or the set-based pass, on G4 passing or the
  rollup, and on an S-06 run.

## Experiment runner (2026-10-29)

The native runner processed **1,000 examples in 13.806 seconds**, or
**72.43 examples/s**, with exactly 1,000 successful fake-provider calls,
no failed target jobs and no paid LLM calls. This measures experiment
creation through the last completed target job, including job leasing,
example reads, the Rust LLM proxy, target/LLM trace ingestion and runner
refills. Dataset creation is outside the timed interval; completion is
polled every 200 ms. There are no evaluators in this throughput workload.

The machine and compose services are those above. This run used the
**debug** Rust binary, a supervised Python worker with 32 concurrent jobs,
an experiment target window of 100, and the default queue/storage settings.
A local threaded HTTP server returns one token immediately for each chat
completion. Other repository verification tests were running concurrently;
this is a reproducible local baseline, not an isolated capacity estimate or
a prediction of throughput against a remote model provider.

Reproduce the workload with
[`test_runner_benchmark.py`](../python/e2e/tests/test_runner_benchmark.py):

```sh
env -u OPENROUTER_API_KEY \
  ORRERY_RUNNER_BENCHMARK=1 \
  ORRERY_LLM_ALLOWED_HOSTS=127.0.0.1 \
  ORRERY_WORKER_CONCURRENCY=32 \
  scripts/e2e.sh -k runner_benchmark -s --tb=no
```

The target is explicitly allowlisted HTTP in local mode; API requests use
the suite's fresh workspace key. The test cleans up its experiment, dataset,
credential and fake server. The script stops its orrery processes and worker.
The benchmark prints its measured duration, throughput and provider-call
count as JSON and asserts that all 1,000 targets succeeded exactly once.


## Campaign load gate status (2026-10-29)

No new **M4 Max / OrbStack baseline** was admitted by the robustness-2 lane.
Its idle precheck measured one-minute load **13.23**, **16 build processes**,
and other Compose containers above **5% CPU** (maximum observed **19.76%**).
AC power passed. Therefore median-of-three ingest, read-path and HTTP queue
lease gates were not run on this shared, busy host. Existing benchmark tables
remain historical measurements; correctness traffic at 1–5 requests/s cannot
replace them. X9 still requires two consecutive idle nightly runs.

[The preflight](../python/tools/robustness_preflight.py) records the evidence.
[The comparator](../python/tools/compare_robustness.py) requires matching machine
and workload configuration, both idle and correctness gates passing, and exactly
three repetitions. It compares median throughput, p50 and p99 to the recorded
baseline with an inclusive **±10%** band; deviations in either direction require
review. A faster run is not silently adopted as a replacement baseline.

Input format (illustrative values, **not measured baselines**):

```json
{
  "machine": "M4 Max / OrbStack",
  "configuration": {"scenario": "L-07", "clients": 64, "requests": 10000},
  "idle_passed": true,
  "correctness_passed": true,
  "repetitions": [
    {"throughput_ops_s": 1000, "p50_ms": 50, "p99_ms": 100},
    {"throughput_ops_s": 1010, "p50_ms": 49, "p99_ms": 99},
    {"throughput_ops_s": 990, "p50_ms": 51, "p99_ms": 101}
  ]
}
```

These admission booleans must come from retained precheck and correctness
artifacts, not from assuming an idle machine or accepting successful HTTP
responses without read/archive verification. Run timing lanes under
`caffeinate -dimsu`; compare using:

```sh
uv run --directory python python tools/compare_robustness.py baseline.json current.json
```

The loadgen currently emits single, batch, multipart, OTLP JSON and OTLP HTTP
protobuf traffic. Its chaos audit here is intentionally restricted to unique
single creates. Compressed SDK framing, gRPC traffic, arbitrary read workloads
and HTTP queue leases still need campaign ledger adapters before their new
baselines can meet RB correctness requirements. The existing in-process queue
bench is not an HTTP worker-lease baseline.

## Review fix pass (2026-11-06)

Changed queries and ingest after the campaign review. These runs share the
machine with another orrery stack (load average 16 to 19 of 16 cores), so they
compare with each other, not with the idle tables above; those tables were
not rerun.

`cargo bench -p orrery-core --bench json`, parse and serialize of 4 MiB of
each shape, before and after the parser took plain strings and numbers without
a serde pass:

| Shape | Before MB/s | After MB/s |
| --- | --- | --- |
| Text | 705 | 691 |
| Escaped strings | 305 | 299 |
| Objects | 100 | 120 |
| Floats | 135 | 296 |
| Small integers | 48 | 99 |

`ORRERY_BENCH_FEEDBACK=0 cargo bench -p orrery-api --bench query`, 1,000,000
events, before and after selecting rollup identities by run first. The same
query alone, as `roots` over every trace, went from 230 ms to 142 ms; without
any identity selection it takes 114 ms, the price of never counting a run
twice.

| Query | Before p50 ms | After p50 ms |
| --- | --- | --- |
| Root runs over 1,500 total tokens, last 24 h | 153 | 133 |
| Root runs over 1,500 total tokens, last 7 days | 365 | 248 |
| Every run by total tokens, last 24 h | 630 | 425 |

`cargo bench -p orrery-api --bench ingest` gained two kinds of rows. Multipart
feedback, one request at a time, 13,000 to 14,000 entries a second at every
size (it was 3,200 before companions were archived per chunk); the largest
request stays well inside the 30 s commit deadline:

| Entries per request | Seconds per request |
| --- | --- |
| 1,000 | 0.08 |
| 5,000 | 0.36 |
| 50,000 | 3.7 |
| 99,000 | 7.6 |

Number-heavy payloads (2 KB of integers and fractions per payload, 16 clients)
ran at 1,138 operations a second with a p50 of 275 ms, the same as 60 KiB text
payloads on this run: the group commit, not parsing, sets the pace. Single
`POST /runs` from 256 clients ran 4 of 4 times without a single answer other
than 202, at 515 to 999 requests a second; any other answer stops the benchmark.
