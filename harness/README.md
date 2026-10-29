# Campaign Rust harness

This is an independent Cargo workspace. Neither binary links an orrery crate.
Rust 1.94 and the root workspace's no-panic/pedantic lint policy apply here too.
`just lint` checks harness formatting and Clippy; `just test` runs its unit
tests. `just check` and the CI check job run all three as named harness steps.
These steps share the root `target/` (or `CARGO_TARGET_DIR` when set) to reuse
dependency artifacts and limit CI disk use. They inherit CI's reduced debug
information setting.

```sh
cargo fmt --manifest-path harness/Cargo.toml --all --check
cargo clippy --manifest-path harness/Cargo.toml --workspace --all-targets --locked -- -D warnings
cargo test --manifest-path harness/Cargo.toml --workspace --locked
cargo build --manifest-path harness/Cargo.toml --workspace --locked
uv run --directory python --locked python -c 'from pathlib import Path; from tools.check_licenses import check, rust_packages; errors = check(rust_packages(Path("../harness"))); print("\n".join(errors) or "Harness licenses pass"); raise SystemExit(bool(errors))'
```

The license command applies the repository allowlist to **all transitive harness
dependencies**. The separate lockfile is not implicitly covered by root `just
lint`. Dependencies use the existing Rust stack plus `hdrhistogram`
(MIT/Apache-2.0) and `socket2` (MIT OR Apache-2.0).

## Load generator

First source `scripts/lib/campaign-guard.sh` from Bash and call `campaign_guard`
before starting the isolated target stack. The guard belongs to stack setup;
calling it again after starting listeners would correctly reject occupied ports.
Use the exported `ORRERY_ENDPOINT` as the target origin. The load generator never
starts, resets or stops a server, and never calls an LLM provider.

```sh
cargo run --manifest-path harness/Cargo.toml --locked -p orrery-loadgen -- \
  --endpoint "$ORRERY_ENDPOINT" --kind mixed --requests 1000 \
  --concurrency 16 --rate 100 --batch-size 4 --seed 42 \
  --ledger harness/target/ledger-42.jsonl
```

Use `--help` for all options. `--kind` selects `single`, `batch`, `multipart`,
`otlp-json`, `otlp-protobuf`, or `mixed` (a fixed round-robin mix). Single sends
one run; the other formats send `--batch-size` runs per request. Each operation
is a completed root span with synthetic inputs/outputs or an OTLP payload
attribute of `--payload-bytes` bytes. LangSmith project selection uses
`session_name`; OTLP uses `langsmith.trace.session_name`. Authentication reads
only `ORRERY_API_KEY` from the environment and marks its header sensitive. No
headers, credentials, URLs or raw response text enter the ledger.

Without `--rate`, at most `--concurrency` requests are in flight and a completion
admits the next request. With `--rate`, arrival `n` is scheduled at `start+n/rate`.
The concurrency cap bounds actual outstanding work; overload creates a logical
backlog without allocating an unbounded task queue. Requests are not skipped or
retried. Latency includes delay from the **intended** arrival, including capacity
wait and producer overhead, so a slow target cannot hide coordinated omission.
The summary reports observed requests/sec and HDR p50/p95/p99 in microseconds
across all attempts, including failed ones. These are request, not span, metrics.
HTTP successes and transport/protocol failures are reported separately; 2xx
alone is not proof of storage correctness or acceptance of every operation.

The same seed, base timestamp, project, payload size, kind, batch size and
request count reproduce identical identities and request bytes regardless of
concurrency or completion order. Set `--base-time-us` to replay exact bytes;
when omitted, the current epoch microseconds are chosen once and recorded in
every ledger row and the summary. Live ingest enforces its timestamp window,
so old reproductions can be rejected. Use a distinct seed for each independent
run: repeated seeds deliberately reuse identities. Measured timestamps and
latencies are inherently nondeterministic.

Requests are limited to a conservative 64 MiB estimate, 16 MiB per payload,
and 100,000 operations; concurrency and batch size should be chosen together
for the machine's memory budget. Responses are capped at 1 MiB. The client uses
native TLS roots with ring, refuses endpoint credentials/query/path components,
does not follow redirects, and times out each complete exchange.

## Ledger v1 and auditing boundary

The file must not exist: accidental overwrite or appending an unrelated run is
refused. Each completed attempt yields one JSON line, ordered by completion:

- `schema_version`, `req` (also the `x-request-id`), `attempt=1`, `protocol`,
  `sequence`, and `generator` (all parameters needed to reconstruct wire bytes).
- `ops`: individual `operation_id`, `kind`, normalized UUID `run` and `trace`,
  OTLP hex `span` when applicable, and field hashes.
- `intended_at_us`, `sent_at_us`, `completed_at_us` are epoch microseconds;
  `latency_us` is intended-to-completed and `service_latency_us` is
  actual-send-to-completed, measured using the monotonic clock.
- `request_bytes`, `request_blake3`, `status` (null on transport failure),
  integer `retry_after_s`, `response_bytes`, `response_blake3`,
  `http_success`, `rejected_spans` for successful OTLP responses, and a bounded
  `error` category. Response digests cover exact bytes; partial/oversize bodies
  have no complete digest. Error messages and arbitrary response fields are
  deliberately not stored because a target can reflect credentials.

`fields` uses `json-blake3:` hashes of serde's JSON field serialization or
explicit null. This is **not** the Python oracle's canonical hash format and
must not be compared to that format directly. Reconstruct the wire fields
from `generator` and `sequence`, then run the oracle canonicalizer when wiring
H2. There is no invented `acked` flag: batch 202 may drop invalid operations,
and OTLP 200 may report partial rejection. Read-back and archive audits decide
per-operation acceptance.

Completed records are written promptly, including during paced waits. Ctrl-C
stops scheduling, drains in-flight requests through their timeout, and syncs
the ledger before returning the partial summary. Ledger write failures fail
the run. Abrupt load-generator process/machine loss can leave outstanding
attempts absent or a partial final line; this ledger is for target fault tests,
not a durable write-ahead journal for crashes of the load generator itself.

## Producer provenance and scope

LangSmith encoders follow
[`langsmith-compat.md` sections 4.2–4.5](../docs/contracts/langsmith-compat.md),
including UTC dotted order, split multipart payload parts, part lengths and
closing CRLF boundary. OTLP uses the public
[OTLP specification](https://opentelemetry.io/docs/specs/otlp/),
[trace protobuf schema](https://github.com/open-telemetry/opentelemetry-proto/blob/v1.5.0/opentelemetry/proto/trace/v1/trace.proto),
and upstream `opentelemetry-proto` message types; JSON IDs are hexadecimal and
64-bit timestamps are decimal strings. ID normalization follows
[`data-model.md` section 3.3](../docs/contracts/data-model.md).
Unit tests independently decode protobuf, compare JSON fields, inspect multipart
boundaries/lengths, verify deterministic seeds and exercise real HTTP scheduling,
ledger refusal, status/partial success and timeout behavior.

This implements the task's initial H1 surface. Compression, chunked SDK-specific
profiles, patches, feedback, attachments, read mixes, gRPC, invalid-operation
mixes, captured SDK byte-shape comparisons and H2's canonical audit integration
remain campaign extensions. No claims of performance gates or no-loss audit are
made by generating traffic alone.

## Fault proxy

[`orrery-faultproxy`](orrery-faultproxy/README.md) controls latency, bandwidth,
connection drop/reset and reversible traffic cuts through a loopback HTTP API.
Its policy updates affect active and new TCP connections; it never parses or
logs database, S3 or TLS payloads. See its README for the control API and limits.
