# LIM boundary verification inventory

The independent input values below come from campaign acceptance criteria
LIM-001–053. `just security limits` runs the HTTP boundary files and named
Rust tests on real stores; `just security` keeps the smaller HTTP cases in
the ordinary gate. Full-size, release-build and wall-clock cases run nightly.

Accepted writes are read back. Whole-request refusals compare every persisted
Postgres and ClickHouse row and every blob byte. Tests of documented partial
acceptance check the retained run and absence of the rejected attachment or
operation; its raw archive is legitimate. Read-only caps compare the retained
result and unchanged stores. Internal queues, byte reservations and timers
use their public components and real stores where persistence is involved.

A cap is not always a rejection. Pagination can clamp or split a page, writer
and archive thresholds flush a group, and preview thresholds truncate. Such
cases assert those documented outcomes, rather than inventing an HTTP error.
The inventory distinguishes remaining sub-limit gaps from passing evidence;
it does **not** claim every compound criterion has exhaustive coverage.

Abbreviations: **P** = `python/security/`; **C** = `crates/`; named files and
functions are permanent tests. The limits runner also runs the existing
integration targets identified below.

| Criterion | Permanent boundary evidence | Remaining qualification |
| --- | --- | --- |
| LIM-001 | P/test_limits.py: native 1 MiB and +1, 201/413, unchanged stores on refusal | Fixed setting |
| LIM-002 | P/test_limit_ingest.py: 64 MiB and +1, 1 MiB lowered; runs, batch, both OTLP HTTP mounts, length/chunked and gRPC | gRPC counts its five-byte frame header |
| LIM-003 | Same: decoded 256 MiB/+1 and lowered 2 MiB, gzip/zstd, runs/batch/OTLP/examples | Example multipart has its own fixed 256 MiB limit |
| LIM-004 | Same and P/test_limits.py: 100,000/+1 and lowered 16, run operations and OTLP spans | Existing ingest integration covers mixed feedback operations |
| LIM-005 | Same: 800,000/+1 multipart parts and lowered 128/+1 | Unknown parts still count |
| LIM-006 | C/orrery-ingest/tests/security_limits.rs: 3,072-byte operation and 128/256-byte value charges; exact budget and +1 | Existing langsmith/OTLP integration covers pre-decode charging |
| LIM-007 | P/test_limit_pressure.py: full default/lowered budget, 5 s/20 ms wait, HTTP 429 + Retry-After, gRPC UNAVAILABLE + RetryInfo, unchanged stores and recovery | Sixteen incomplete bodies reserve capacity without allocating 1 GiB |
| LIM-008 | P/test_limit_ingest.py: zstd 8 MiB window and next representable 9 MiB window, 422/OTLP unreadable status | Window descriptors cannot express 8 MiB + 1; run, OTLP and example multipart are bracketed |
| LIM-009 | P/test_limit_envelopes.py: 65,536/65,537 bytes of first boundary and part headers, runs/examples | B3-F007: both accept +1 with writes; strict, expiring failure |
| LIM-010 | P/test_limit_timeouts.py: real TCP idle 30 s, total 120 s and example 300 s, 400 and unchanged stores; ingest security_limits also exercises lowered clocks | Clock assertions use scheduler tolerance, not exact wall-clock equality |
| LIM-011 | P/test_limit_depth.py: release run/feedback/example depth 1,000 readback and 1,001 rejection; P/depth_probe.py: fresh macOS/H8 processes | B3-F002 no longer reproduces on macOS debug, so its probe is a normal test; classification in FINDINGS.md |
| LIM-012 | P/test_limit_payloads.py: project 1,024/1,025 bytes and NUL, run/sessions/batch/OTLP header and span attribute | An HTTP header cannot carry NUL; the span attribute exercises it |
| LIM-013 | Ingest security_limits: inclusive receive −400 d/+24 h and ±1 microsecond; lowered one day/one hour | Exact clock boundary is below HTTP arrival-time jitter; route-level cases in existing ingest integration |
| LIM-014 | P/test_limit_payloads.py: 65,536/65,537 bytes, six LangSmith fields, five mapped OTLP fields, example inputs/outputs; full readback and offload pointers | OTLP has no serialized-object mapping |
| LIM-015 | Same plus core security_limits: first 8 KiB and a four-byte character straddling the cut | Full payload remains retrievable |
| LIM-016 | P/test_limit_payloads.py: native previews at 2,048/2,049 Unicode code points; core security_limits tests preview primitive | Comparison run, example inputs and reference outputs also bracketed through the API |
| LIM-017 | Same and core security_limits: 1,024/1,025 metadata/thread bytes, fallback key, full retained payload | Both thread-source conventions covered in core |
| LIM-018 | P/test_limit_payloads.py: OTLP 8,192/8,193 string bytes, truncated list and complete raw archive | Independently parameterized span, resource and instrumentation-scope attributes |
| LIM-019 | Same and P/test_limit_datasets.py: run/example content type 255/256; run part dropped, example 422; no rejected attachment blob | Run raw archive and valid run are expected effects |
| LIM-020 | Blob security_limits: 8 MiB/+1 full attachment roundtrip; existing attachment unit tests stream multipart data | A gate around the real filesystem multipart backend proves four 8 MiB parts in flight, the fifth waiting, no partial readable object, and complete byte/hash readback |
| LIM-021 | Ingest security_limits: 262,144 and lowered 64 identities, eviction at +1 | Real-store langsmith test proves evicted duplicates only increase event_count; balanced UUID suffixes exercise all cache shards |
| LIM-022 | Ingest security_limits: 64 MiB and lowered 4 KiB deferred event accounting, +1 overflow; existing langsmith `updates_without_project_wait_for_their_create` | Real-store langsmith test retains unresolved updates before 60 s and persists them afterward with 250 ms and lowered 50 ms resolution |
| LIM-023 | Storage security_limits: 100,000 rows/+1 and lowered 16; 8 MiB −1/exact/+1 groups and lowered 64 KiB; 250 ms/lowered 20 ms flush; existing writer integration covers partitions, acknowledgement and shutdown | Default/lowered exact buffer saturation, eight/two in-flight inserts and 30 s/50 ms stalled-write deadline also verified; byte accounting includes fixed event overhead |
| LIM-024 | Blob security_limits: 8 MiB/+1/lowered 64 KiB, 10,000 records/+1/lowered 16, 250 ms/lowered 20 ms, envelope 64 KiB/+1 | Group byte accounting includes envelope and 64 bytes of record bookkeeping; not a maximum request size |
| LIM-025 | API security_limits: default 1 GiB/lowered 1 MiB reservations and 5 s/lowered 20 ms 429/recovery; P/test_limit_pressure.py: 64 MiB payload page, +1 split, single oversized run retained | Only documented credential touches ignored in refused reads |
| LIM-026 | P/test_limit_queries.py: every OpenAPI GET `limit`, 1/200/0/201/-1/abc, exact status and no mutation | Generated from OpenAPI parameters |
| LIM-027 | Same: compatibility query 0/100/101/500 accepted with page cap | Existing langsmith_reads integration also exercises paging |
| LIM-028 | Same: sessions/datasets/examples/versions 1/100/101/-1 and offsets 1,000,000/+1 | B3-F005: sessions offset accepts +1; strict, expiring failure |
| LIM-029 | Same: feedback 100/101 clamping and offset 1,000,000/+1 | Read-only oracle |
| LIM-030 | Same: sessions 50/+1, query IDs 1,000/+1, project IDs 50/+1, example read/delete 1,000/+1 | B3-F006: runs/query accepts 1,001 IDs; strict, expiring failure |
| LIM-031 | P/test_limit_datasets.py: 20,000/+1 examples in bulk/multipart, 100/+1 attachments per example, 1,000/+1 per request, 64 MiB/+1 legacy JSON, native 1,000/+1/zero | Positive from-runs uses a 600-second client allowance for 1,000 real lookups |
| LIM-032 | Same and P/test_limit_fields.py: dataset names/UTF-8/NUL, splits 64/+1 and names 256/+1, tags 256/+1/latest, attachment names 1,024/+1 | Field grammar can impose additional constraints below length ceilings |
| LIM-033 | Storage security_limits: 50,000/50,001 trace runs with exact count, 1,000/1,001 multi-trace lookup; core security_limits: 512/513 parent edges | Core parent reference and existing real-store rollups both run |
| LIM-034 | Storage security_limits: exact 8,192-run median and repeated deterministic 8,193-run reads; existing 160,000-run test | Real ClickHouse |
| LIM-035 | Core security_limits: 100/101 keys, 20/21 labels, JSON values 256/257 bytes still counted in n | Real-store feedback integration runs in the limits lane too |
| LIM-036 | P/test_limit_queries.py and storage experiments integration: request caps, 2,000/2,001 page runs, 100/101 repetitions, 50/51 per key, 100/101 per run, 10,000/10,001 page feedback, 500/501 comment/value previews | Real ClickHouse readback |
| LIM-037 | P/test_limit_fields.py, test_limit_actions.py and core security_limits: all scalar/map bounds, concurrent 499→500 with one 409, 501st refused; compiled 128 KiB program boundary | Regex bytecode uses whole instructions: independently bracket adjacent repeat counts at the fixed library budget |
| LIM-038 | Field/action files: URL/model/header/rpm/tpm bounds and credential test max_tokens 1/4,096/0/4,097 | Accepted credential checks enqueue a job, then are cancelled; no outbound provider |
| LIM-039 | P/test_limit_proxy.py: request 4 MiB/+1, response 8 MiB/+1 and lowered 64 KiB, total 120 s/lowered 1 s; LLM client test: default TLS connect 10 s and existing lowered 100 ms | Failed outbound calls may account job usage and touch provider last_used_at; all other persisted fields remain unchanged |
| LIM-040 | P/test_limit_worker.py: every lease/heartbeat/failure/result range and first invalid value | Lease and job readback, no mutation on rejection |
| LIM-041 | Queue security_limits: enqueue 10,000/+1, reaper 500/+1 and lowered 16, default/lowered retry additions and polling; core backoff caps and worker long-poll bounds | 500/501 siblings verified in real Postgres; background timer at −1 ms/exact/+1 ms verifies default 5 s/15 s and lowered clocks |
| LIM-042 | P/test_limit_fields.py: evaluator scalar, template, schema, property, enum, feedback-key, source, timeout and memory bounds | One-byte code is invalid Python independently of its length; expected 400 and no effect |
| LIM-043 | Field/action files plus scheduler integration: field bounds, exact 400-day/+1-microsecond/future backfill range, 200-job and lowered pages, 2,000/lowered queue cap and resume, existing 1,001-experiment dataset case | 500/+1 scan rows, 120-second settle horizon and 2-second live scheduler ticks are verified on real stores, also lowered |
| LIM-044 | Field/action files: dry run 0/60/61/-1, repetitions/target limits and annotation 0/1/1,000/1,001 | Accepted dry-run jobs are cancelled; no worker provider call |
| LIM-045 | P/test_limit_fields.py: 128/129/empty/space; existing observe unit tests include control characters | HTTP parsers can reject CR/LF before request-ID middleware |
| LIM-046 | Server security_limits: lowered connections 4/+1 and default header 10 s; Linux-only full 16,384/+1 test | Full cap not verified on macOS: client ephemeral range exhausted first; Linux CI probe still needs coordinator confirmation |
| LIM-047 | Ingest pricing integration: default/lowered project TTL and price polling; auth unit cache tests: 10-second expiry and 60-second touch boundary | Missed-notification lifetime checks deliberately do not subscribe to invalidation notices |
| LIM-048 | API health: delayed real-CH readiness fails at 2 s; storage security_limits: four/two heavy reads with next waiting, unchanged store; existing bounded-read/query-timeout tests | Full 4 GiB exhaustion, default five-second CH connect stall and 25-second shutdown budget partition remain fault sub-gaps |
| LIM-049 | Server security_limits: default 1→2→4→8→16→32→60 backoff and 60-second reset; lowered clocks too | Actual child processes, cleaned up on completion |
| LIM-050 | Blob security_limits: 23-hour and exactly 24-hour blobs retained, 24 h + 1 s orphan selected/deleted | Paused Tokio clock brackets the real background timer at 3,600 s −1 ms/exact/+1 ms, and lowered 50 ms |
| LIM-051 | Core security_limits: exact five-minute inactivity and one-hour open-root status thresholds, ±1 microsecond | API integration uses explicit historical project/event timestamps at 299/300/301 and 3,599/3,600/3,601 seconds; exact microsecond comparisons remain in core |
| LIM-052 | P/test_limit_compat.py: feedback 1 MiB/+1 and identity-only encoding, 413/422 and unchanged stores | Fixed setting |
| LIM-053 | P/test_limit_worker.py: all six worker environment ranges at endpoints and first invalid values | Synthetic token only; settings errors never expose a credential |

## Reproduction and resource decisions

- Default values are literals from the acceptance criteria, not imported from
  product validators. Lowered settings are repeated where the relevant public
  component or server configuration exposes them.
- Read/write fixtures use fresh `orrery_it_<uuid>` databases, avoiding previous
  20,000-example fixtures in later complete-store snapshots. Teardown drops
  both databases, terminates servers, and the runner removes its Compose volumes.
- HTTP timeout tests use scheduler tolerance. Statistical latency comparisons
  are separate and require the campaign's quiet-machine precheck.
- The full connection-count case is Linux-only. On this macOS host the ephemeral
  client range is 49,152–65,535 (16,384 ports), shared with all processes. A trial
  exhausted that range before verifying 16,385 connections; it is not a server
  finding. The suite does not change host sysctls or other implementers' processes.
- Zstd windows advance from 8 MiB to 9 MiB at this descriptor exponent. Regex
  program allocation advances in instructions. These are explicitly adjacent
  representable values, not fabricated one-byte encodings.


## Remaining fault-probe work

LIM-048 still lacks independent probes for actual 4 GiB query-memory
exhaustion, a five-second ClickHouse TCP-connect stall, and the complete
25-second shutdown budget split across worker stop, HTTP drain and storage
flush. The suite checks the configured query-memory limit in ClickHouse's
query log, bounded heavy-read admission, read/query timeouts and readiness;
those checks do not discharge these three fault cases. No 4 GiB exhaustion
was attempted on this busy shared Docker host.

A local listen-backlog experiment on port 44513 did not produce a usable
connect stall: macOS established the small backlog trial and reset a later
connection (errno 54) in the larger trial. All trial sockets were closed.
No host firewall, sysctl, other project's container or network was changed.
The connect/shutdown cases need a controlled fault fixture; they are not
reported as product failures or passing controls.
