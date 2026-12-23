# orrery architecture

> **Status:** target architecture for v1 (LangSmith core parity), as of
> 2026-10-29. Milestones 2a and 2b implement tracing, feedback, versioned
> datasets and examples, SDK and native experiments, evaluators and rules,
> annotation queues, the job queue, worker API and Python worker. The UI
> is being built ([implementation status](#implementation-status)).
> This document describes the implementation and the constraints every
> change must respect. Decisions are recorded under `docs/adr/`
> ([ADR 0001](adr/0001-record-architecture-decisions.md)); unresolved
> decisions are marked **Open question**.

The interfaces between components are fixed by three checked-in contracts
([ADR 0010](adr/0010-checked-in-contracts.md)):
[LangSmith compatibility](contracts/langsmith-compat.md),
[the canonical data model](contracts/data-model.md) and
[orrery's API](../api/openapi.yaml). Where this document and a contract
differ in detail, the contract wins.

The infrastructure choices come from the
[infrastructure research report](research/infrastructure-research.tr.md)
(Turkish, 2026-10-27). The report's long-term recommendation is a custom Rust +
S3 trace engine; v1 deliberately starts from the report's ClickHouse fallback
path with an event model and a raw event archive, so the custom engine stays a
backend swap rather than a rewrite ([ADR 0003](adr/0003-clickhouse-with-an-event-model.md)). The
[deviations table](#18-deviations-from-the-research-report) lists every place
where v1 differs from the report.

## Contents

1. [Goals and non-goals](#1-goals-and-non-goals)
2. [V1 scope](#2-v1-scope)
3. [System overview](#3-system-overview)
4. [The orrery binary and its roles](#4-the-orrery-binary-and-its-roles)
5. [Request flows](#5-request-flows)
6. [Data model](#6-data-model)
7. [Tenancy and auth](#7-tenancy-and-auth)
8. [BYOK credential encryption](#8-byok-credential-encryption)
9. [Job queue, rate limiting and fairness](#9-job-queue-rate-limiting-and-fairness)
10. [Evaluators](#10-evaluators)
11. [API surface](#11-api-surface)
12. [UI architecture](#12-ui-architecture)
13. [Testing strategy](#13-testing-strategy)
14. [Deployment: local now, AWS later](#14-deployment-local-now-aws-later)
15. [Self-observability](#15-self-observability)
16. [Extension hooks](#16-extension-hooks)
17. [Open questions](#17-open-questions)
18. [Deviations from the research report](#18-deviations-from-the-research-report)
19. [Architecture decision records](#19-architecture-decision-records)

## 1. Goals and non-goals

### Goals (v1)

orrery is an agent tracing and evaluation platform. Its first goal is parity
with the core of LangSmith:

- The official `langsmith` Python and JS SDKs work **unchanged** when
  `LANGSMITH_ENDPOINT` points at orrery, including `evaluate()`.
- Any OpenTelemetry exporter can send traces over OTLP (HTTP protobuf, HTTP
  JSON, gRPC), with OTel GenAI semantic conventions, OpenInference and
  LangSmith/Langfuse-style attributes normalized into one internal model.
- Traces can be searched, inspected, grouped into threads, scored with
  feedback, collected into versioned datasets, evaluated in experiments by
  LLM-as-judge and code evaluators, and reviewed in annotation queues.
- One command runs everything locally; the same binary scales out by role.

### Later goals (not built now, must not be blocked)

| Later goal | What the v1 design already does for it |
| --- | --- |
| Long-running autonomous "AI workers": spans open for hours, separate start/update/heartbeat/end events, crashed "zombie" spans detected by heartbeat TTL | A run is a sequence of events from day one; `heartbeat` is a reserved event kind; open runs are visible; per-run `last_event_time` is kept ([section 16.1](#161-ai-workers-and-multi-agent-traces)) |
| Multi-agent cross-process traces (W3C `traceparent`/`baggage`, LangSmith `langsmith-trace`, OTel span links) | Storage is keyed by trace id, never assembled per request; parents may arrive after children; OTLP span links are stored |
| Decision-model evaluators (Cloudflare Clef / TypeSafe Jev "System One API": typed questions to calibrated probabilities) | A `DecisionProvider` interface is planned next to `LLMProvider`; feedback can hold full probability distributions |
| Insights / failure clustering, replay | Every raw ingested request is archived append-only; payloads are kept outside the trace engine |
| Custom Rust + S3 trace engine (DataFusion, Parquet, Vortex) replacing ClickHouse | All trace access goes through the `Storage` trait; the raw archive can be replayed into a new engine |
| AWS deployment (S3 blobs, stateless roles on EKS), hosted multi-tenant SaaS with BYOK | Stateless roles, `object_store` for blobs, `workspace_id` leads every key, KMS-ready envelope encryption |

### Non-goals for v1

- Prompt hub, playground, deployments, insights agent, decision models,
  alerts, SSO, billing, AWS infrastructure-as-code.
- A SQLite local mode (deferred; local mode uses Postgres and ClickHouse in
  docker compose).
- Kafka or any other message broker.
- Langfuse's proprietary ingestion API. Langfuse compatibility means OTLP plus
  `langfuse.*` attribute mapping (Langfuse itself deprecated the old API).
- A general-purpose log or metrics store.

### Design principles

1. **A run is a sequence of events**, not a mutable row. Current state is
   derived by merging events.
2. **Compatibility at the wire.** Existing SDKs must work without code
   changes; the wire format is the contract, verified by end-to-end tests.
3. **Everything raw is archived.** Storage can be rebuilt or replayed into
   another engine from the archive.
4. **Narrow interfaces around every stateful dependency**, each with
   conformance tests: `Storage`, `BlobStore`, `JobQueue` and `KeyWrapper` in
   Rust; `LLMProvider`, `DecisionProvider` and `CodeSandbox` in the Python
   worker.
5. **One binary, several roles.** Local mode and the cloud run the same code.
6. **Tenancy in every key.** `workspace_id` is the first column of every
   trace-storage sort key and is required by every query.
7. **Real verification.** Tests run against real ClickHouse, Postgres, SDKs
   and LLM providers, not mocks ([ADR 0008](adr/0008-testing-with-real-containers-and-openrouter.md)).

## 2. V1 scope

| # | Area | v1 capability |
| --- | --- | --- |
| 1a | LangSmith-compatible ingest | `GET /info`, `POST /runs`, `PATCH /runs/{run_id}`, `POST /runs/batch`, `POST /runs/multipart` (optional zstd), 409 on duplicate run create, plus the project/session, feedback, dataset/example and `evaluate()` endpoints the SDK uses ([section 11.2](#112-langsmith-compatible-api)) |
| 1b | OTLP ingest | Traces over HTTP (protobuf + JSON, gzip) and gRPC; GenAI semconv (`gen_ai.*`), OpenInference, `langsmith.*`/`langfuse.*` attributes normalized; raw attributes kept |
| 2 | Tracing UI + API | Workspaces and tracing projects; runs table with filters (run type, status/error, latency, tokens, cost, tags, metadata key/values, time range, root-only); full-text search over inputs/outputs; trace tree + waterfall; run detail (inputs, outputs, error, metadata, events, token usage, cost); threads; project stats (volume, error rate, latency p50/p99, tokens, cost over time) |
| 3 | Feedback | Create/list feedback on runs (key, score, value, comment, correction, source human/api/model); feedback stats in tables |
| 4 | Datasets and experiments | Datasets with versioned examples (inputs, reference outputs, metadata, splits); examples from runs; experiments via SDK `evaluate()` or orrery's own runner; comparison view (side by side, per-example scores, aggregates) |
| 5 | Evaluators | LLM-as-judge (prompt + output schema + model via an OpenAI-compatible BYOK provider, e.g. OpenRouter); Python code evaluators (minimally sandboxed); online rules on projects (filter + sampling rate); offline evaluators on datasets/experiments; evaluator executions are traced |
| 6 | Annotation queues | Add runs or threads to queues; reviewer UI with a rubric; results stored as feedback |
| 7 | Tenancy and auth | Organization > workspaces > projects; workspace-scoped API keys (`x-api-key`); simple local mode; BYOK credentials encrypted at rest (AES-256-GCM envelope, master key from env, KMS later) |

### Implementation status

As of 2026-10-29. "Built" means implemented and covered by unit,
integration (real ClickHouse, Postgres, S3-compatible store) and, where
the SDKs reach it, end-to-end tests.

| Part | Status |
| --- | --- |
| LangSmith ingest (`/runs`, `/runs/batch`, `/runs/multipart` with attachments and `feedback.*` parts), OTLP over HTTP and gRPC | Built |
| Trace store: event model, merge on read, offload, raw archive, group commits, memory budgets | Built |
| Costs from model prices (seed rows, `orrery admin sync-prices`, `/api/v1/model-prices`), token and cost rollups | Built |
| Reads: `/api/v1` workspaces, projects, runs (query, detail, payloads, attachments), traces (tree, query), threads, stats, API keys; LangSmith sessions, `GET /runs/{id}`, `POST /runs/query`, attachment downloads | Built |
| `orrery replay`, `/metrics`, request ids, JSON logs, `/healthz`, `/readyz`, roles, admin commands | Built |
| Feedback: LangSmith `/feedback` and orrery's `/api/v1/feedback` (create, read, list, update, delete), feedback configs (`/api/v1/feedback-configs`) and the checks of feedback against them, feedback filters and stats on runs and projects | Built |
| Datasets, versions, tags and examples: LangSmith's `/datasets` and `/examples` endpoints (the multipart platform endpoints with attachments and the legacy JSON ones), orrery's `/api/v1/datasets` (examples, versions, tags, examples from runs, example attachments) | Built |
| Experiments: the SDK's `evaluate()` and `aevaluate()` end to end (sessions on a dataset version, the final PATCH, `evaluate()` on an existing experiment), orrery's `GET /api/v1/experiments`, `GET /api/v1/experiments/{id}` and `POST /api/v1/experiments/compare` with aggregates and a derived status | Built |
| orrery's experiment runner (`POST /api/v1/experiments`, cancel and retry): pinned versions and evaluator revisions, repetitions, bounded target concurrency, progress | Built |
| The orrery-side LLM judge of contract test 6 (a dataset rule whose judge scores the runs of an SDK `evaluate()` experiment) | Built |
| BYOK storage: envelope encryption, provider credentials and workspace data keys in `orrery-meta`, `orrery admin rotate-master-key` and `shred-workspace-keys` | Built |
| `/api/v1/provider-credentials` (create, list, read, update and rotate, delete, test from this process or through a worker, and one chat completion a person asks for) and the LLM proxy (`/api/v1/worker/llm/chat/completions`) with the egress policy of `orrery-llm` | Built |
| Edited steps that an agent is replayed from (`/api/v1/replays`: create, list by trace, read, delete; [ADR 0045](adr/0045-replay-an-agent-from-an-edited-step.md)); orrery keeps the edit and runs nothing | Built |
| `orrery-replay` ([`python/replay`](../python/replay/README.md)): runs an agent again from such a step, answering the steps before it from the trace | Built for `@traceable` functions and OpenAI chat completions |
| Evaluators (`/api/v1/evaluators`: LLM-as-judge and code, checked when written, versioned revisions, the dry run of `POST /evaluators/test`) and evaluator rules (`/api/v1/evaluator-rules`: project, dataset and experiment rules, sampling, grace periods, backfills, statistics; [ADR 0016](adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md)) | Built |
| Annotation queues: native CRUD, run/thread membership and run filters, expiring reservations, rubric reviews, skip and progress; both SDKs' queue management and run membership | Built |
| LangSmith feedback-config create/list/update/delete and JavaScript `feedbackConfig` on feedback creates | Built |
| Job queue (`orrery-queue`: enqueue, fair and rate-limited leases with job keys, heartbeats, completion, failures with backoff, cancel, retry, the reaper, LLM call accounting, wake-ups) | Built |
| Worker API (lease with long polls, heartbeat, complete, fail; worker tokens), job keys and their grants on the run, trace, example, feedback and LangSmith ingest endpoints, `/api/v1/jobs` (list, read, retry, cancel) | Built |
| The `worker` role's loops: the lease reaper, the queue depth gauges and the orphaned-blob sweep (also in the `all` role) | Built |
| The `worker` role's rule scheduler (one leader under an advisory lock, fresh and settle scans, backfills held back by the queue's depth) | Built |
| The `worker` role's experiment orchestration (transactional completion, refill and cancellation, cross-process row locks) | Built |
| Local mode's supervised worker (`ORRERY_WORKER_COMMAND`: an ephemeral worker token, a scrubbed environment, restarts with backoff, the forwarded shutdown) | Built |
| Python eval worker runtime (`python/worker`, `orrery-worker`): settings, the worker API client, the lease loop with bounded concurrency, heartbeats, graceful shutdown that releases jobs in flight, backoff, the thin OpenAI-compatible adapter over the LLM proxy, a job-kind registry with `credential_check`, `evaluate_run` and `run_experiment_target` | Built |
| The worker's `evaluate_run` (an LLM judge through the proxy, code in a sandboxed subprocess, the evaluator run tree in `evaluators`, deterministic feedback, error feedback) | Built |
| The worker's `run_experiment_target` (chat templates through the proxy, pinned examples, target trace and reference example) | Built |
| UI and serving its assets from the binary | In progress: the binary serves the UI at `/` in the `all` and `api` roles, and the shell, Traces, Projects, Trace detail (tree, waterfall, step detail and feedback), Threads, Stats and Feedback are built; [docs/ui.md](ui.md) has the full list |
| Export of orrery's own traces over OTLP, OpenAPI export command | Planned |

## 3. System overview

```mermaid
flowchart LR
    subgraph clients["Clients"]
        lsdk["langsmith SDK<br/>Python / JS"]
        otel["OpenTelemetry SDK<br/>or Collector"]
        browser["Browser<br/>React SPA"]
    end

    subgraph bin["orrery binary: --role all | api | ingest | worker"]
        http["HTTP server<br/>axum"]
        grpc["OTLP gRPC server<br/>tonic"]
        ingest["Ingest pipeline<br/>decode, normalize, offload,<br/>archive, group commit"]
        api["Query and management API<br/>LangSmith-compatible reads"]
        bg["Worker role<br/>rule scheduler, lease reaper,<br/>experiment orchestration"]
        queue["Job queue<br/>orrery-queue"]
    end

    pyw["orrery-worker<br/>Python eval workers"]
    llm["LLM provider<br/>OpenAI-compatible, BYOK"]

    ch[("ClickHouse<br/>run_events, runs, feedback")]
    pg[("Postgres<br/>metadata, jobs")]
    blob[("Blob store<br/>payloads, attachments,<br/>raw event archive")]

    lsdk -- "/langsmith/*" --> http
    otel -- "OTLP/HTTP" --> http
    otel -- "OTLP/gRPC" --> grpc
    browser -- "/api/v1/*, UI assets" --> http
    http --> ingest
    grpc --> ingest
    http --> api
    ingest --> ch
    ingest --> blob
    ingest --> pg
    api --> ch
    api --> pg
    api --> blob
    api --> queue
    bg --> ch
    bg --> queue
    queue --> pg
    pyw -- "lease jobs, read runs,<br/>write feedback and evaluator runs" --> http
    pyw --> llm
```

### Stores

| Store | Holds | Why |
| --- | --- | --- |
| ClickHouse (26.x; 26.8 LTS locally) | `run_events` (append-only events), `runs` (merged state), `feedback_v2` | Columnar analytics over high-volume, append-heavy trace data; text index (GA since 26.2) for search ([ADR 0003](adr/0003-clickhouse-with-an-event-model.md)) |
| Postgres 18 | Organizations, workspaces, projects, API keys, datasets, examples and versions, evaluators, rules, annotation queues, provider credentials, the job queue | Transactional metadata with constraints; `FOR UPDATE SKIP LOCKED` queue on the same database ([ADR 0004](adr/0004-postgres-for-metadata-and-the-job-queue.md)) |
| Blob store (`object_store`: local filesystem now, S3 later) | Offloaded payload fields (> 64 KiB), attachments, the raw event archive, large example payloads | Keeps large bytes out of ClickHouse; the archive is the replay source ([ADR 0006](adr/0006-payload-offload-and-raw-event-archive.md)) |

### Crates and packages

| Path | Responsibility |
| --- | --- |
| `crates/orrery-core` | Domain types shared by every crate: ids, run events, merge semantics, filter AST, feedback, errors |
| `crates/orrery-storage` | The `Storage` trait and its ClickHouse implementation; owns all ClickHouse SQL and the schema migrations for ClickHouse |
| `crates/orrery-meta` | Postgres metadata store (sqlx, migrations) |
| `crates/orrery-blob` | `BlobStore` over `object_store`: payload offload, attachments, raw archive segments, signed attachment URLs binding original size/hash; legacy URLs use trusted retained attachment metadata |
| `crates/orrery-ingest` | LangSmith-compatible and OTLP decoding, attribute normalization, offload, archive, group commit |
| `crates/orrery-api` | axum routers: orrery API (`/api/v1`), LangSmith-compatible reads and management, worker API, the LLM proxy, UI assets |
| `crates/orrery-llm` | Outbound LLM calls of the LLM proxy ([ADR 0013](adr/0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md)): the egress policy, a connector that resolves, checks every address and connects to a checked one, and a bounded OpenAI-compatible client (hyper, rustls on ring, the system's roots) |
| `crates/orrery-tls` | Shared lazy native trust for outbound HTTP; successful roots cached across blob and LLM clients ([ADR 0019](adr/0019-lazy-system-trust-for-outbound-http.md)) |
| `crates/orrery-queue` | Postgres-backed job queue: enqueue, fair rate-limited lease, completion, retries, reaper, job keys, LLM call accounting; on `orrery-meta`'s pool and notifications |
| `crates/orrery-eval` | Evaluation orchestration ([ADR 0016](adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md)): the `evaluate_run` jobs of rules, dry runs and experiments (payload, grants, rate limits), the rule scheduler and native experiment orchestration; it issues no SQL of its own |
| `crates/orrery-server` | The `orrery` binary: CLI, configuration, role selection, wiring, shutdown |
| `python/worker` | `orrery-worker`: leases jobs, executes experiment chat targets, runs LLM-as-judge and code evaluators, writes feedback and traces through the orrery API |
| `python/replay` | `orrery-replay`: runs an agent again from an edited step of its trace, in the agent's own process ([ADR 0045](adr/0045-replay-an-agent-from-an-edited-step.md)); wraps the `langsmith` SDK |
| `python/e2e` | End-to-end tests with the real `langsmith` and OpenTelemetry SDKs |
| `ui/` | React SPA |

No crate other than `orrery-storage` may issue ClickHouse SQL, and no crate
other than `orrery-meta` and `orrery-queue` may issue Postgres SQL. This keeps
the storage swap in [section 16.3](#163-a-custom-storage-engine-behind-the-storage-trait)
contained.

## 4. The orrery binary and its roles

One Rust binary, `orrery`, runs every server role. The role is chosen with
`--role` (env `ORRERY_ROLE`); `all` is the default and is local mode.

| Role | Runs | Scales with |
| --- | --- | --- |
| `all` | Every role below in one process | One machine (local mode) |
| `api` | orrery REST API (`/api/v1`), LangSmith-compatible management and read endpoints (sessions, feedback, datasets, examples, annotation queues and feedback configs; [LangSmith compatibility](contracts/langsmith-compat.md)), the worker API for Python workers, UI assets (planned) | UI and SDK read traffic |
| `ingest` | The LangSmith-compatible `/langsmith/runs` group (create, patch, batch, multipart, plus the few run reads under that prefix), OTLP/HTTP and OTLP/gRPC | Ingest volume |
| `worker` | Background loops: the rule scheduler (one process at a time leads, ticking every 2 s; [section 5.4](#54-online-evaluator-job)), the lease reaper (every 5 s), the queue depth gauges (every 15 s) and the orphaned-blob sweep (hourly; [data model 8.3](contracts/data-model.md#83-blob-key-layout)), plus experiment orchestration every 2 s and the hourly job compactor (one process at a time; [section 9](#9-job-queue-rate-limiting-and-fairness)). The `all` role runs these loops too (later: zombie detection). It serves only `/healthz`, `/readyz` and `/metrics` | Number of rules and jobs |

Every role runs on a Tokio runtime with 8 MiB thread stacks: JSON decoding and
encoding recurse once per level, and the accepted depth of 1,000 must fit in
every build profile.

Every role is stateless: all durable state is in ClickHouse, Postgres and the
blob store. In a split deployment the load balancer routes by path prefix
only: `/langsmith/runs`, `/langsmith/otel`, `/v1/traces` and gRPC go to
`ingest`, everything else to `api`.

**Off-role requests.** Every role serves `/healthz`, `/readyz`,
`GET /langsmith/info`, and `/metrics` on its selected listener. With
`ORRERY_METRICS_LISTEN` configured, `/metrics` exists only on that dedicated
listener and the main listener answers 404. Signed attachment downloads exist
on `all`, `api` and `ingest` with a signing key; `worker` never mounts them,
even with a configured signing key (LangSmith fallback 501).
A path that another role serves
answers **501** in its surface's error shape, so a misrouted request says
why instead of looking unknown: `/api/v1/*` with an `Error` body (`code`
`not_implemented`) in the `ingest` and `worker` roles; `/langsmith/*`
with `{"detail"}` where the role does not serve it (the run routes
outside `ingest`, sessions outside `api`); `POST /v1/traces` with a
`google.rpc.Status` (`UNIMPLEMENTED`) outside `ingest`. Paths no role
serves are 404.

The Python eval worker (`orrery-worker`) is a separate process in every mode.
It talks to orrery only over HTTP (the worker API, the LLM proxy and the
normal ingest/feedback APIs), never directly to Postgres or ClickHouse.

**Local mode supervises the worker** ([ADR 0015](adr/0015-local-mode-supervises-the-python-worker.md)):
with `ORRERY_WORKER_COMMAND` set, `orrery --role all` runs that command
(`/bin/sh -c`, its own process group) with an ephemeral worker token and
its own URL in `ORRERY_WORKER_TOKEN` and `ORRERY_WORKER_URL`, an
environment without orrery's secrets or provider keys, restarts it with
backoff (1 s doubling to 60 s, reset by a run of 60 s) when it exits,
and on shutdown stops it first (SIGTERM to its process group, then
SIGKILL after a third of the shutdown timeout; unless set, the worker's
`ORRERY_WORKER_SHUTDOWN_GRACE_SECONDS` is half of that, so it releases
its unfinished jobs before it could be killed) while the HTTP server
still serves its last calls. The worker is started once the HTTP
listener is bound. `just run` and `scripts/e2e.sh` set it; split roles
never spawn workers.

### Configuration

Every setting is a flag of `orrery` with an `ORRERY_*` environment variable
(the flag wins), typed and validated at startup by
`crates/orrery-server/src/config.rs`, which reports every invalid setting at
once by name and never echoes a value. Secrets are hidden from `--help`,
redacted in `Debug` output and left out of the startup log line. Settings
marked *validated* are checked now and used by the components that later
milestones add.

| Setting | Purpose | Local default |
| --- | --- | --- |
| `ORRERY_ROLE` | Server role: `all`, `api`, `ingest`, `worker` | `all` |
| `ORRERY_LISTEN` | HTTP listener | `127.0.0.1:8484` |
| `ORRERY_CLICKHOUSE_URL` | ClickHouse HTTP endpoint (`http://` or `https://`, no credentials in the URL) | `http://127.0.0.1:18123` (see `deploy/.env.example`) |
| `ORRERY_CLICKHOUSE_USER`, `ORRERY_CLICKHOUSE_PASSWORD` | ClickHouse credentials (the password is a secret) | `orrery` / `orrery-dev` |
| `ORRERY_CLICKHOUSE_DATABASE` | Database holding orrery's tables (created by the migrations) | `orrery` |
| `ORRERY_CLICKHOUSE_QUERY_TIMEOUT_MS` | Server execution limit (`max_execution_time`); at least 1,000. Client operations also stop 20 % later, with the shorter read deadline below applied to reads. A write (all its attempts) fails after 30 s | `30000` |
| `ORRERY_TRACE_READ_TIMEOUT_MS` | Monotonic deadline for each trace-store read of a few runs or a page (run and trace reads, run and trace queries, threads), including waiting for a heavy-read slot and all its backend requests; 1–300,000 ms. The effective deadline is the smaller of this setting and 120 % of the query timeout. Expiry is 503 with `Retry-After: 1` on both API surfaces. Ingest's own identity lookups are not user reads: they wait as long as a write. Feedback mutations, including the reads that prepare them, have 120 % of the query timeout | `3000` |
| `ORRERY_TRACE_HEAVY_READ_TIMEOUT_MS` | The same deadline for aggregates over a range (project statistics, totals and feedback statistics, experiment aggregates and comparisons, rule scans), whose cost grows with the range and which a retry only repeats; 1–300,000 ms, capped the same way. A store that says nothing at all still fails them with 503 sooner, through a liveness check: after the read deadline and then 27 s of silence, or twice the read deadline if that is longer, so about 30 s by default. A slow answer or a refusal from ClickHouse is not silence | `36000` |
| `ORRERY_CLICKHOUSE_MAX_QUERY_MEMORY_BYTES`, `ORRERY_CLICKHOUSE_HEAVY_READS` | The most memory one query may use (`max_memory_usage`; grouping spills to disk past half of it), so one tenant's heavy reads fail with 503 instead of exhausting the server for everyone; and how many heavy reads one process runs at once (more wait for a turn within their read deadline; the server stops a read before its client gives up on it, and a read abandoned anyway keeps its turn for a second while ClickHouse cancels it on the closed connection, so a turn covers the query's whole life): every read that scans or merges a time range rather than a few runs by id, namely run queries (the runs table, full-text search, LangSmith's `/runs/query`), trace queries, changed runs (rule ticks), project statistics, totals and feedback statistics, threads, and experiment aggregates and comparisons | 4 GiB, `4` |
| `ORRERY_CLICKHOUSE_HEAVY_READ_THREADS`, `ORRERY_CLICKHOUSE_HEAVY_READ_PRIORITY`, `ORRERY_CLICKHOUSE_HEAVY_READ_QUEUE` | How heavy reads yield to ingest ([ADR 0040](adr/0040-heavy-reads-yield-to-ingest.md)): the `max_threads` of one heavy read (0 sizes them from the server, half its cores across a process's heavy reads, with fewer turns where half cannot cover them: one read of one thread on two cores, publishing the result only after every excess turn has returned and been retired; cancellation restores pending reservations); the ClickHouse `priority` of heavy reads, above 1 making every other query of the process priority 1 so the server pauses a heavy read while one runs (0 or 1: none); and how many heavy reads may wait for a turn, past which one is answered 503 with `Retry-After` at once | `0`, `8`, `64` |
| `ORRERY_PARENT_SETTLE_SECONDS` | How long a rootless trace must receive nothing before `root_only` run listings list its runs whose parent never arrived, marked `parent_missing` ([ADR 0041](adr/0041-runs-whose-parent-never-arrived.md)); 0–86,400 | `120` |
| `ORRERY_WRITER_MAX_BATCH_ROWS`, `ORRERY_WRITER_MAX_BATCH_BYTES`, `ORRERY_WRITER_FLUSH_INTERVAL_MS` | Group commit: a group is inserted at this many rows or bytes, or this long after its first write. The archive's group commit uses the same bytes and interval, so a request waits about as long for both | `100000`, 8 MiB, `250` |
| `ORRERY_WRITER_BUFFER_BYTES` | Bytes of queued and in-flight writes before writers wait (or get 429/503); the trace writer and the archive writer each have a budget of this size | 256 MiB |
| `ORRERY_WRITER_CONCURRENCY` | Inserts (and archive segment writes) running at once ([benchmarks](benchmarks.md)) | `8` |
| `ORRERY_DATABASE_URL` | Postgres connection URL (a secret: it may hold the password) | `postgres://...@127.0.0.1:15432/orrery` |
| `ORRERY_DATABASE_MAX_CONNECTIONS` | Postgres pool size | `10` |
| `ORRERY_DATABASE_FEEDBACK_LOCK_CONNECTIONS` | Postgres connections feedback writers hold their advisory locks on, across trace-store and archive writes: a pool of its own, opened on demand, so a stalled store never takes connections from other routes, worker leases or key lookups. It bounds how many feedback writes run at once; more wait as long as for any Postgres connection, then answer 503. A write needs exactly one: it reads the deletion fence on the connection that holds its lock (tested: `crates/orrery-api/tests/feedback_lock_pool.rs`) | `16` |
| `ORRERY_MIGRATE` | Apply pending ClickHouse and Postgres migrations at startup | on in the `all` role, off otherwise |
| `ORRERY_BLOB_URL` | Blob store root: `file://<path>` (created if missing; every write is fsynced before it returns) or `s3://<bucket>[/<prefix>]`, whose region, endpoint (for S3-compatible services) and credentials come from the standard `AWS_*` variables (`AWS_REGION`, `AWS_ENDPOINT_URL`, `AWS_ALLOW_HTTP`, static keys, web identity, ECS and instance credentials) | `file://./.orrery/blobs` |
| `ORRERY_OTLP_GRPC_LISTEN` | OTLP gRPC listener of the `all` and `ingest` roles | `127.0.0.1:4317` |
| `ORRERY_MASTER_KEY` | Base64 256-bit master key for BYOK envelope encryption ([section 8](#8-byok-credential-encryption)); its id (`local-` and 16 hex digits of a SHA-256 of it) is stored with every data key it wraps. Without it, storing and using provider credentials is refused | none (required once a credential is stored) |
| `ORRERY_PREVIOUS_MASTER_KEYS` | Earlier master keys, base64, comma-separated: data keys they wrapped can still be unwrapped, so `orrery admin rotate-master-key` can rewrap them under `ORRERY_MASTER_KEY` without downtime | unset |
| `ORRERY_LLM_ALLOWED_HOSTS` | Hosts (names or addresses) and CIDR networks the LLM proxy may reach although they resolve to private or reserved addresses (a customer gateway on the internal network); in local mode an allowlisted host may also be reached over `http://` ([ADR 0013](adr/0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md)) | unset |
| `ORRERY_LLM_CONNECT_TIMEOUT_MS`, `ORRERY_LLM_TIMEOUT_MS`, `ORRERY_LLM_MAX_RESPONSE_BYTES` | The LLM proxy's limits per provider call: opening the connection, the whole call (the response body included; 504 beyond), and the response read (502 beyond) | `10000`, `120000`, 8 MiB |
| `ORRERY_AUTH` | `local` (no auth on loopback) or `api-key`; `local` is refused unless `ORRERY_LISTEN` and, in the roles that serve it, `ORRERY_OTLP_GRPC_LISTEN` are loopback addresses ([section 7](#7-tenancy-and-auth)) | `local` when listening on loopback |
| `ORRERY_BOOTSTRAP_API_KEY` | An `orr_…` key to register at startup when no organization exists yet: creates the organization, a workspace named `default` (with its `default` project) and this key (only its hash is stored); ignored once an organization exists | unset |
| `ORRERY_HTTP_ALLOWED_ORIGINS` | Additional browser origins admitted in local mode; exact HTTP(S) origins, comma-separated | unset |
| `ORRERY_PUBLIC_URL` | External base URL for links orrery returns (attachment URLs) | local mode: the request's scheme and host; API-key mode: the listener's own origin ([ADR 0029](adr/0029-attachment-url-origin-outside-local-mode.md)) |
| `ORRERY_URL_SIGNING_KEY` | Base64 256-bit HMAC key for self-authorizing attachment URLs ([LangSmith compatibility 7.3](contracts/langsmith-compat.md#73-attachment-urls)); the same in every process, so required in the `api` role; only processes that have it serve the downloads, and an `ingest` process needs it to list attachments in `GET /langsmith/runs/{id}` | generated per process in `all` mode |
| `ORRERY_INGEST_MAX_BODY_BYTES`, `ORRERY_INGEST_MAX_DECODED_BYTES` | The largest request body as sent (an OTLP/gRPC message frame included), and what it may decompress to (413, gRPC `RESOURCE_EXHAUSTED`, beyond either) | 64 MiB, 256 MiB |
| `ORRERY_INGEST_BUFFER_BYTES`, `ORRERY_INGEST_BUFFER_WAIT_MS` | Memory the ingest requests in flight may hold together (raw bodies, decoded bodies and what they decode into; at least the body limit plus twice the decoded limit plus 3 KiB per operation of the operation limit), and how long a request waits for room before it is answered 429 | 1 GiB, `5000` |
| `ORRERY_INGEST_MAX_OPERATIONS` | The most operations (LangSmith runs and feedback entries, OTLP spans) one request may hold, and an eighth of the parts a multipart request may hold (413 beyond) | `100000` |
| `ORRERY_INGEST_MAX_START_AGE_DAYS`, `ORRERY_INGEST_MAX_START_AHEAD_HOURS` | The accepted window of run start times around the receive time ([data model 3.1](contracts/data-model.md#31-run-identity)) | `400`, `24` |
| `ORRERY_INGEST_IDENTITY_CACHE_RUNS` | Run identities cached per process (duplicate creates, updates without project) | `262144` |
| `ORRERY_API_READ_BUFFER_BYTES` | Memory the reads in flight may hold together for run payloads (LangSmith run reads and queries, payload downloads): a read reserves its payloads (offloaded ones at their stored size, inline ones at their largest, three times over for the text, the parsed value and the response) before it reads them, and is answered 429 with `Retry-After` when there is no room within 5 s. The `ingest` role, which serves the LangSmith run reads too, uses the default | 1 GiB |
| `ORRERY_SHUTDOWN_TIMEOUT_MS` | How long a graceful shutdown may take: a supervised worker's stop gets a third of it first, then the requests in flight half of the rest, storing the buffers what remains | `25000` |
| `ORRERY_WORKER_COMMAND` | A shell command (`/bin/sh -c`) that runs an eval worker, which the `all` role supervises ([ADR 0015](adr/0015-local-mode-supervises-the-python-worker.md)); set in another role it is refused. `just run` and `scripts/e2e.sh` set it to the locked `orrery-worker` of `python/` | unset |
| `ORRERY_LOG_FORMAT` | Log lines on stderr: `text` (human-readable, coloured only when stderr is a terminal) or `json` (one object per line with the fields of every enclosing span, the request id among them); `RUST_LOG` sets the level filter | `text` |
| `ORRERY_METRICS_LISTEN` | A listener of its own for `GET /metrics` ([section 15](#15-self-observability)); unset, `/metrics` is served on `ORRERY_LISTEN` | unset |

Commands are subcommands next to the server flags, which are global and may
come before or after them:

- `orrery migrate` applies the ClickHouse and Postgres migrations and exits.
  Startup migration and this command take a Postgres advisory lock of the
  deployment first, so processes started together migrate one at a time and
  each ClickHouse migration is applied and recorded once (ClickHouse has no
  locks of its own; AC CFG-019). Taking it fails fast, after the Postgres
  `acquire_timeout`, when Postgres does not answer (AC CFG-009); while another
  process holds it, a process waits and logs every 10 s.
- `orrery admin create-organization --name <name>`,
  `orrery admin create-workspace [--organization <id>] --name <name>` (the
  default organization when omitted) and
  `orrery admin create-api-key --workspace <id> --name <name> [--expires-at <RFC 3339>]`
  create tenants outside local mode ([section 7](#7-tenancy-and-auth)). They
  write to Postgres directly (a migrated schema is required) and print one
  JSON object on stdout; `create-api-key` prints the new key there, once.
  Logs always go to stderr.
- `orrery admin create-worker-token --name <name>`, `list-worker-tokens`
  and `revoke-worker-token --id <id>` manage the worker tokens of eval
  worker fleets ([ADR 0014](adr/0014-worker-tokens-and-lease-bound-job-keys.md)):
  only a prefix and a SHA-256 of each are stored, and `create-worker-token`
  prints the token once.
- `orrery admin rotate-master-key` rewraps every workspace data key under
  `ORRERY_MASTER_KEY`, reading those of `ORRERY_PREVIOUS_MASTER_KEYS`
  (secrets are not re-encrypted); `orrery admin shred-workspace-keys
  --workspace <id>` destroys a workspace's data keys
  ([section 8](#8-byok-credential-encryption)).
- `orrery admin sync-prices [--url <models API>] [--from-file <path>]`
  imports global model prices from OpenRouter's public models API (or a
  saved response of it): a row for each model with fixed prices that has
  no imported row yet or whose price changed, in one transaction
  ([data model 9](contracts/data-model.md#9-tokens-and-cost)). It prints
  how many models it read, skipped and added.
- `orrery admin erase-workspace --workspace <id> --yes` erases a workspace
  ([data model 4.4](contracts/data-model.md#44-personal-data)).
- `orrery replay [--workspace <id>]... [--allow-existing]` rebuilds the
  trace store from the raw event archive into the ClickHouse database
  `--clickhouse-database` names (created and migrated), with the
  metadata store of `ORRERY_DATABASE_URL` and the archive of
  `ORRERY_BLOB_URL`; it refuses a database that already holds events of
  a replayed workspace unless `--allow-existing` ([section 6.6](#66-raw-event-archive-and-replay)).
  It prints, per workspace, the segments and records read and the
  records written, skipped and failed.
- Planned: OpenAPI export (`openapi`).

Startup connects to every store and fails fast when Postgres does not
answer or the blob store refuses a write (ClickHouse connections open
lazily; `/readyz` reports them), registers `ORRERY_BOOTSTRAP_API_KEY` when
no organization exists, resolves the local-mode default workspace
(creating it on first start), and starts the archive writer. Archive
segment keys carry a node id: `$HOSTNAME` (the pod name on Kubernetes)
lowercased with other characters than `[a-z0-9-]` replaced, else
`orrery-` and 8 random hex digits.

The HTTP server closes a connection whose client does not send a
request's headers within 10 s (a half-sent request would otherwise hold
it for ever) and serves at most 16,384 connections at once. So that the cap is
reachable where a container or service manager starts it with a soft open-file
limit of 1,024, orrery raises its soft `RLIMIT_NOFILE` at startup to 32,768 (or
the hard limit, if lower, which it then logs).
An answer given before a request's body was read to its end, as a refusal on
the headers is, says `Connection: close`: the connection cannot take another
request until that body is gone, so a client is told, not left to find out.
The same 10 s limit applies while an HTTP/1 connection waits for its next
request, so an idle connection closes at 10 s. An answer on a connection
that stays open announces it: `Keep-Alive: timeout=9`, a second below the
limit and derived from it. An HTTP/2 answer carries no such header.

On SIGTERM or Ctrl-C a supervised local worker is stopped first, within
a third of `ORRERY_SHUTDOWN_TIMEOUT_MS`, while the servers still serve
its last calls; then the HTTP server and the OTLP gRPC server stop taking
requests and finish the ones in flight (either failing stops both), for
at most half of the rest of the timeout (connections still open then
are dropped, and their clients retry), then the archive writer and the
storage writer store every buffered write (each within its write
deadline), and the Postgres pool closes, before the process exits: the
whole shutdown stays within the timeout, below the 30 s grace period of
a Kubernetes pod. The last log line says how many buffered writes could
not be stored, if any.

## 5. Request flows

### 5.1 LangSmith SDK ingest

The SDK's background thread batches operations and prefers
`POST /runs/multipart`, falling back to `/runs/batch` if multipart returns 404.
`post` and `patch` operations for the same run are coalesced client side when
both are queued.

```mermaid
sequenceDiagram
    autonumber
    participant SDK as langsmith SDK
    participant I as orrery ingest
    participant M as Metadata cache and Postgres
    participant B as Blob store
    participant C as ClickHouse
    SDK->>I: GET /langsmith/info
    I-->>SDK: version, batch_ingest_config, instance_flags
    SDK->>I: POST /langsmith/runs/multipart (zstd)
    I->>M: authenticate x-api-key, resolve workspace and project (cached)
    I->>I: decompress, parse post/patch/field/attachment/feedback parts
    I->>I: assign request_id and a seq block, normalize ops into run events
    I->>C: batched identity lookup, only for ops that lack identity or project
    I->>B: put payload fields over 64 KiB and attachments
    I->>I: add raw request and events to the group commit
    par every 250 ms or 8 MiB, whichever comes first
        I->>B: write raw archive segment
    and
        I->>C: INSERT INTO run_events (materialized view updates runs)
    end
    I-->>SDK: 202 Accepted
```

- **Acknowledgement means durable and visible:** the response is sent only
  after the raw archive segment and the ClickHouse insert containing the
  request have both succeeded (group commit). If either fails, the request
  fails with 5xx and the SDK retries. A request waits at most 30 seconds for
  them: a store that accepts connections and stays silent could otherwise
  hold it through the store client's own timeouts and retries, past what
  clients wait for. It is answered 503 with `Retry-After`; a group that still
  completes holds a request nobody acknowledged, as for a client that
  disconnected, and the retry's duplicate field values merge idempotently.
- **The storage side of the group commit** is the writer of
  `orrery-storage`: concurrent writes are inserted together, one `INSERT`
  per table, at 100,000 rows, 8 MiB or 250 ms after the group's first
  write, with at most 8 inserts at once ([configuration](#configuration)).
  Queued writes hold permits of a 256 MiB byte budget, so a full buffer
  makes writers wait, or fail at once with an overload error that ingest
  turns into 429/503. A single-operation request (`POST /runs`,
  `PATCH /runs/{id}`, sent from the traced code itself when the SDK does
  not batch) is urgent: it closes its archive group and its insert group
  at once instead of waiting up to 250 ms, taking every write already
  queued behind it, and a closed group keeps taking queued writes while
  it waits for an insert slot, so concurrent single operations share
  inserts and segments instead of costing one each. The feedback companions
  of a chunk go to the archive as one batch, so they share a segment however
  the tasks are scheduled. Client-side batching was measured against
  ClickHouse `async_insert` and one insert per request: it sustains more
  events per second with a steadier p99 under load, and it is the batching
  the raw archive needs anyway ([benchmarks](benchmarks.md)). orrery's
  ClickHouse connections set `async_insert = 0`, so the server (whose
  default is `async_insert = 1` since 24.x) does not buffer each group
  again.
- **Duplicates:** `POST /runs` for a run whose start event already exists
  returns **409**, which the SDK treats as success; it is checked against
  the in-process identity cache, then ClickHouse. In `/runs/batch` and
  `/runs/multipart`, a create of a run created earlier in the same request
  or stored by this process (the identity cache) is dropped and the request
  succeeds; batches never read ClickHouse for it, since an id lookup would
  scan the workspace's run-id bloom filters on every request. Duplicate
  detection is best-effort; correctness never depends on it, because
  merges are idempotent with respect to field values (a duplicate only
  raises `event_count`).
- **Bounded memory:** a request's raw body is read whole (the archive
  stores it as received; a chunked body has no length to check up front)
  and decoded as a stream from it, so attachments flow to the blob store
  and are never held (their names and metadata are, and those are reserved
  per part). The raw body and the decoded JSON are reserved from
  a process-wide budget (`ORRERY_INGEST_BUFFER_BYTES`) as they are read; a
  request that finds no room within `ORRERY_INGEST_BUFFER_WAIT_MS` is
  answered 429 with `Retry-After` (after its body is read to the end and
  discarded, so the client gets the answer instead of a broken pipe), and
  a body whose next chunk does not arrive within 30 s, or that is not
  complete within 120 s, is abandoned (400), so a stalled or trickling
  client cannot hold its reservation. A request that holds
  nothing waits in line for room, but at most one request at a time
  waits for more while holding some: any other that would have to is
  answered 429 at once and releases what it holds, so requests that
  together want more than the budget never all wait for each other
  (livelock). A compressed JSON body is decompressed once to measure it,
  then reserved in one step and decompressed into a buffer of that size. Decompression stops at
  `ORRERY_INGEST_MAX_DECODED_BYTES` (413), and a zstd frame may not ask
  for a window over 8 MiB (what levels 1 to 19 use; 422 otherwise).
  What a body decodes into is not proportional to its bytes (a 3-byte
  `{}` operation becomes about 3 KiB of candidate, placement and event, a
  2-byte `0,` a 32-byte JSON value, an 8-byte `{"a":0},` a map of about
  640 bytes), so before a body is decoded its operations, values and JSON
  objects are counted without building anything (a scan
  of the JSON text, a walk of the protobuf wire format): a request may
  hold at most `ORRERY_INGEST_MAX_OPERATIONS` operations (and a multipart
  request 8 parts per operation of that limit; 413 beyond), and it
  reserves 3 KiB per operation, 128 to 256 bytes per value and 640 bytes
  per JSON object on top of its bytes before decoding, and five to eight copies of its text as lenient
  decoding reads it, capped at twice the decoded limit (413 when that exceeds
  the whole budget).
  Dropped operations are counted, never kept one by one.
- **Updates without project** (Python's `update_run(..., trace_id=...,
  dotted_order=...)`) take their run's project from the same request's
  create, the identity cache or ClickHouse; one whose run is not stored yet
  is acknowledged (its request is archived) and kept in a bounded
  in-memory queue that is resolved again every 250 ms for up to 60 s,
  then written to `default` ([LangSmith compatibility 4.7](contracts/langsmith-compat.md#47-project-resolution)).
  Shutdown writes what the queue holds; after a crash, the queued updates
  are only in the archive until a replay.
- **Project resolution:** from `session_id` or `session_name` on the run, else
  the `default` project. Unknown project names are created on first use, as
  LangSmith does. Both lookups are cached per process for 60 s. A project
  deleted or renamed through the process that ingests (always so in the
  `all` role) is forgotten at once, so runs sent right after go to a new
  project of that name; one deleted or renamed through another process (a
  split deployment) is forgotten when that change's notification arrives
  (`orrery_cache`, below), within milliseconds; only a missed
  notification leaves the 60 s bound, and a listener that reconnects
  forgets every cached lookup.
- **Feedback parts** (`feedback.{id}`) in multipart requests are checked
  against their keys' feedback configs, filed under their runs (the
  request's own runs first) and written to `feedback_v2` with the
  request; a part that does not fit its key's config is dropped and
  counted like an invalid operation, and its position is recorded in the
  archive envelope so a replay drops it too
  ([data model 8.4](contracts/data-model.md#84-raw-event-archive)).

### 5.2 OTLP ingest

```mermaid
sequenceDiagram
    autonumber
    participant O as OTel SDK or Collector
    participant I as orrery ingest (HTTP or gRPC)
    participant B as Blob store
    participant C as ClickHouse
    O->>I: ExportTraceServiceRequest (protobuf or JSON, gzip)
    I->>I: authenticate, resolve project from header or resource attribute
    I->>I: remove identity attributes (the workspace's effective set, ADR 0034)
    I->>I: map each span to one run event (ids, times, status, kind, links)
    I->>I: normalize gen_ai.*, OpenInference, langsmith.* and langfuse.* attributes
    I->>B: offload large fields
    par group commit
        I->>B: write raw archive segment
    and
        I->>C: INSERT INTO run_events
    end
    I-->>O: ExportTraceServiceResponse with partial_success for rejected spans
```

- Endpoints: `POST /v1/traces` (the standard OTLP/HTTP path, so
  `OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:8484` works),
  `POST /langsmith/otel/v1/traces` (where the LangSmith SDK's OTel mode sends),
  and the gRPC `TraceService/Export` on `ORRERY_OTLP_GRPC_LISTEN`. HTTP
  bodies are protobuf (`application/x-protobuf`) or OTLP/JSON
  (`application/json`), any other type is 415; `Content-Encoding` gzip or
  zstd (others 415); gRPC messages may be compressed with gzip or zstd
  (`grpc-encoding`; others `UNIMPLEMENTED`).
- Identity attributes (`user.email` and the other keys of
  `docs/contracts/identity-attributes-v1.json`, adjusted per workspace) are
  removed before mapping, and the removed keys are recorded per archive record
  ([data model 4.4](contracts/data-model.md#44-personal-data)).
- Auth: `x-api-key` (what the LangSmith OTel exporter sends, empty without
  a key) or `Authorization: Bearer` (common for OTel exporters and
  Collectors), on both OTLP paths and as gRPC metadata. The workspace
  header is `X-Workspace-Id` (`X-Tenant-Id` on `/langsmith/otel/v1/traces`).
  Project: span attribute `langsmith.trace.session_id` or `session_name`,
  else the `Langsmith-Project` header, else a resource attribute
  (`langsmith.project`, `orrery.project`), else `default`
  ([data model 3.1](contracts/data-model.md#31-run-identity)).
- **One pipeline.** OTLP requests take the LangSmith path's steps and
  limits ([section 5.1](#51-langsmith-sdk-ingest)): the raw body is read
  within `ORRERY_INGEST_MAX_BODY_BYTES` and the process-wide memory budget
  (gRPC included: the message is read from the HTTP/2 stream like an HTTP
  body, not buffered by the gRPC library), decompressed as a stream within
  the decoded limit, decoded and normalized on the blocking pool, then
  offloaded, archived as received and written through both group commits.
  A request with a single span closes its groups at once (a
  `SimpleSpanProcessor` exports from the traced code path).
- **Decoding** is lenient where producers are: text fields are read as
  bytes and decoded with U+FFFD (prost would refuse the whole request for
  one invalid UTF-8 string; the Collector does not validate either), and
  OTLP/JSON accepts what the Collector accepts (snake_case keys, enum names,
  64-bit integers as numbers or strings, base64 ids). prost's recursion
  limit bounds nested attribute values.
- **Mapping:** a completed span becomes a single `end` event that carries
  every field; a span without an end time becomes a `start` event, so an
  SDK that later sends in-progress spans (our future heartbeat processor)
  shows open runs; heartbeats will map to `heartbeat` events of the same
  run.
- Normalization rules are data-driven and versioned (the GenAI conventions are
  still "Development" status and churn; their attributes moved to their own
  repository in 2026). LangSmith's own attributes win over OpenInference's,
  which win over values inferred from `gen_ai.*`; the raw attribute map is
  always kept (long strings cut to 8 KiB in the `attributes` column, whole
  in the archive). The rules are tested against exports captured from the
  instrumentations themselves ([data model 4.1](contracts/data-model.md#41-fields)).
- **Responses** follow the OTLP specification: 200 (gRPC `OK`) with an
  `ExportTraceServiceResponse` whose `partial_success` counts the spans
  that were not stored and says why without request contents (invalid ids,
  a field of the wrong type, an unknown session id, a start time outside
  the window); a `google.rpc.Status` body in the request's encoding for a
  request refused as a whole: 400 / `INVALID_ARGUMENT` for an unreadable
  body, 401 / `UNAUTHENTICATED`, 403 / `PERMISSION_DENIED`, 413 /
  `RESOURCE_EXHAUSTED`. A store that fails or is unavailable is 503 /
  `UNAVAILABLE`, not 500, because OTLP clients do not retry a 500 and a
  retried export merges idempotently.
- Backpressure: the process-wide memory budget; a request that finds no
  room within `ORRERY_INGEST_BUFFER_WAIT_MS` is answered 429 (HTTP) with
  `Retry-After`, `UNAVAILABLE` with a `RetryInfo` detail (gRPC), and a
  full writer buffer or an unavailable store 503 / `UNAVAILABLE` likewise.
  The request size limit follows the OTLP recommendation (64 MiB,
  configurable). **Open question:** per-workspace budgets, so one tenant
  cannot take the whole buffer.

### 5.3 UI query

```mermaid
sequenceDiagram
    autonumber
    participant U as Browser (React SPA)
    participant A as orrery API
    participant P as Postgres
    participant C as ClickHouse
    participant B as Blob store
    U->>A: POST /api/v1/runs/query (projects, time range, filter, cursor)
    A->>P: resolve session to workspace scope, check project
    A->>C: merge-on-read over runs, filters, time range, page
    C-->>A: run rows with previews only
    A->>C: feedback stats for the page
    A-->>U: JSON page and next cursor
    U->>A: GET /api/v1/traces/{trace_id}
    A->>C: merged state of every run in the trace (skeleton, no payloads)
    A-->>U: tree and timings for the waterfall
    U->>A: GET /api/v1/runs/{run_id}/payloads/outputs
    A->>B: fetch the offloaded value if the field was offloaded
    A-->>U: full value
```

- Every query carries a `WorkspaceScope` obtained from authentication and a
  bounded time range; the storage layer refuses unbounded scans.
- Full-text search runs against the text index on the `run_events` payload
  text (full values, or previews of offloaded values) and resolves the matching
  runs to their current state
  ([section 6.4](#64-clickhouse-layout)).
- Trace loads return a skeleton (ids, parent, name, type, times, status,
  tokens, cost) so large traces stay small on the wire; payloads are fetched
  per run on demand.

### 5.4 Online evaluator job

```mermaid
sequenceDiagram
    autonumber
    participant W as orrery worker role
    participant C as ClickHouse
    participant P as Postgres
    participant E as orrery-worker (Python)
    participant A as orrery API
    participant L as LLM provider
    loop every rule tick (seconds)
        W->>P: load enabled rules and their watermarks
        W->>C: runs_changed(since = watermark): ended runs received in (watermark, now - grace], filter, hash sampling
        W->>P: insert jobs, ON CONFLICT (idempotency_key) DO NOTHING, advance watermark
    end
    E->>A: POST /api/v1/worker/jobs/lease (long poll)
    A->>P: fair, rate-limited lease with FOR UPDATE SKIP LOCKED
    A-->>E: job with run reference, evaluator config and a job key
    E->>A: fetch run inputs, outputs and reference outputs (job key)
    E->>A: chat completion through the LLM proxy (job key)
    A->>L: decrypted key, egress-checked address, bounded call
    A->>P: correct the token bucket with the actual usage, add it to the job
    A-->>E: provider response
    E->>A: ingest the evaluator run tree into the evaluators project (job key)
    E->>A: write feedback: source model, source_run_id, deterministic id (job key)
    E->>A: complete job with feedback ids (worker token)
```

- Rules are evaluated on **merged state after a grace period**, so late
  updates (token usage, outputs) are seen. Sampling is deterministic:
  `hash(rule_id, run_id) < sampling_rate`, so re-scans never change the sample.
- The idempotency key `rule:{rule_id}:run:{run_id}:evaluator:{evaluator_id}`
  makes re-scans and overlapping ticks harmless. Feedback written by a job has
  a deterministic id derived from that key, so a retried job overwrites rather
  than duplicates.
- The watermark is based on the server receive time (`last_received_at`,
  read through the `runs_changed_in` view), not on client-reported end times, so
  client clock skew does not change eligibility, and each tick reads only the runs that changed
  ([data model 5.6](contracts/data-model.md#56-implementation-in-clickhouse)).
- **As built** (`orrery-eval`, [ADR 0016](adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md)):
  a rule scans with two cursors over (`last_received_at`, start time,
  run id): the **fresh** one up to `now - grace` (10 s by default) and
  the **settle** one up to `now - max(grace, 120 s)`, which rescans the
  same runs once more and catches the rows that became visible to reads
  after the fresh cursor had passed their receive time (a slow write, an
  update that waited for its run's create). A rule evaluates runs that
  ended, match its filter (`is_root = true` without one) and were not
  written by a job, sampled by the hash of
  [data model 11](contracts/data-model.md#11-datasets-examples-and-experiments).
  Pages of 500 runs are read, and each page's jobs are enqueued in the
  transaction that moves its cursor, only when the cursor is still where
  the page was read (the rule row locked): a restart resumes after the
  last page and two schedulers enqueue a page once. One process leads
  (a session-level advisory lock on a dedicated connection, checked
  before every tick; the others retry every 5 s); a tick walks the
  enabled rules, least recently scanned first, up to 8 at a time (each
  rule's pages and cursors are its own, so one slow scan or backfill page
  does not hold the others), starting rules within 10 s, and adds a
  page or two of each rule's backfill while it has fewer than 2,000
  queued backfill jobs. Dataset rules scan the dataset's 1,000 newest
  experiments in one read; a run's reference example (with the
  experiment's dataset version) is the judge's `reference_outputs`.
  Project rules' jobs are interactive, dataset and experiment rules'
  experiment priority, backfills backfill priority.
- For the default filter, settled missing-parent runs form a second bounded
  stream ([ADR 0041](adr/0041-runs-whose-parent-never-arrived.md)). Its position
  is the whole trace's latest selected receive time, the child's start time
  and run id; the summary keeps the child's receive time. Both streams apply
  eligibility before their limit and share a cursor only through their common
  completed prefix, capped at the queue's 10,000-job transaction limit. A
  concrete position at the upper receive bound resumes within that timestamp;
  the end-of-window position follows all its concrete positions. The existing
  page budget and atomic enqueue/cursor transaction also cover these pages.
  The job key still evaluates one logical run id, not every conflicting identity.
- Grace is an exact eligibility boundary (`last_received_at <= now - grace`).
  The default 2 s tick is a cadence after a completed pass, not a per-run
  latency bound under backlog. The monotonic work budget is checked between
  rules; an in-progress rule may finish its bounded pages. Scheduler wall and
  monotonic clocks are independently injectable for tests; lease fencing keeps
  Postgres time. Ingest/scheduler clocks must be synchronized. A backward wall
  clock does not rewind committed cursors. Rows made visible after both cursors
  passed their receive time require explicit backfill; the settle horizon does
  not guarantee discovery after arbitrary write delay. See
  [ADR 0026](adr/0026-domain-time-authority.md).
- The job names the evaluator revision it evaluates with; its key may
  read that revision, the run and its example, write its evaluator run
  tree into `evaluators` (the root starts at the job's first lease, so
  every attempt names the same run identity) and the job's feedback on
  the run (its `source_run_id` is that root), and call the judge's
  model. Evaluator errors (a missing template value, an answer that
  does not parse or fit, code that raised or ran out of time or memory,
  a provider that refused) are error feedback on every key and fail the
  job without a retry; transient failures retry, and on the last
  attempt are error feedback too.

### 5.5 Offline experiment

An experiment is a tracing project linked to a dataset version; its root runs
carry `reference_example_id`. A missing target template variable produces a
non-retryable errored target run/result without a provider call. Direct runner
and rule evaluations remain independent, with distinct deterministic feedback
IDs and trigger provenance (ADR 0017).

```mermaid
sequenceDiagram
    autonumber
    participant S as langsmith SDK evaluate()
    participant U as Browser
    participant A as orrery API
    participant P as Postgres
    participant Q as Job queue
    participant E as orrery-worker
    participant C as ClickHouse
    alt SDK-driven experiment
        S->>A: read dataset and examples (as_of a version)
        S->>A: POST /langsmith/sessions with reference_dataset_id
        loop each example, on the client
            S->>A: target runs with reference_example_id (multipart ingest)
            S->>A: feedback from client-side evaluators
        end
        S->>A: PATCH /langsmith/sessions/{id} with final metadata (no end_time)
    else orrery runner
        U->>A: POST /api/v1/experiments (dataset, version, target, evaluators)
        A->>P: create the experiment project
        A->>Q: one target job per example
        E->>Q: lease target job via the worker API
        E->>A: ingest the target run with reference_example_id (job key)
        E->>Q: complete the target job with the run id
        Q->>Q: enqueue the experiment's evaluator jobs for that run
    end
    Note over A,Q: evaluator rules attached to the dataset also enqueue jobs for experiment runs
    U->>A: POST /api/v1/experiments/compare (experiment ids)
    A->>C: per-example join of root runs and feedback, aggregates
    A-->>U: side-by-side rows and aggregate scores
```

- Comparison aggregates are computed server side in ClickHouse, never in the
  browser (Braintrust hit browser memory limits doing this client side).
  Rows, aggregates, the derived experiment status and their limits are
  specified in [data model section 11](contracts/data-model.md#11-datasets-examples-and-experiments).
- **orrery's runner (decided, [ADR 0017](adr/0017-orrery-s-experiment-runner.md)).**
  `POST /api/v1/experiments` pins a dataset version, the target and its
  evaluators' revisions, creates the experiment project and its runner
  row, and keeps at most `max_concurrency` target jobs of the experiment
  queued or leased: refills (at creation, at each target job's completion
  or failure, and on the `worker` role's orchestration tick) take the next
  (example, repetition) items from a cursor under the runner row's lock.
  A target run has a deterministic id, starts at its job's first lease and
  is written once its attempt's outcome is known (a transient failure
  writes nothing; a target error is an errored run and a result). The
  completion of a target job enqueues the experiment's evaluator jobs for
  its run in the same transaction. The runner's state (`running`,
  `finished`, `cancelled`) and progress come from its jobs; experiments
  can be cancelled and their failed items retried.
- **Target kinds (decided).** v1's runner has one target kind: an
  OpenAI-compatible chat target (a message template whose variables come
  from the example's inputs, a model, a provider credential and call
  parameters), executed by the worker through the LLM proxy
  ([ADR 0013](adr/0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md)),
  so a target run never sees a provider key either. The target's `kind`
  field is an open enumeration: an HTTP endpoint target (orrery calls the
  customer's agent) comes later without changing the experiment's
  shape.

## 6. Data model

### 6.1 Identifiers

| Entity | Id | Source |
| --- | --- | --- |
| Organization, workspace, project, dataset, example, evaluator, rule, queue, credential, API key, job | UUID (v7 when generated by orrery) | Server-generated, or client-supplied where the LangSmith SDK supplies ids (examples, sessions, feedback) |
| LangSmith run | `run_id`, `trace_id`: UUID | Client-supplied (UUIDv7 by default in current SDKs; v4 accepted) |
| OTLP span | `trace_id`: the 16-byte OTel trace id as a UUID. `run_id`: UUID made of `span_id ‖ trace_id[8..16]`; `parent_run_id` built the same way from `parent_span_id` | Derived deterministically at ingest, so re-sent spans and links map to the same run without lookups. The OTel ids are recomputed on demand (`span_id = run_id[0..8]`), matching the LangSmith SDK's own mapping ([data model 3.3](contracts/data-model.md#33-otel-ids-and-langsmith-ids)) |
| Run event | `event_id`: UUID derived from (`request_id`, operation index); `seq`: UInt64 | Assigned at ingest and recorded in the raw archive, so replay reproduces identical events |
| Feedback | UUID | Client-supplied (SDK) or deterministic from the job idempotency key (evaluators) |

`seq` comes from a per-process hybrid clock (microseconds since the epoch,
bumped by one whenever it would not increase), so it is unique and increasing
within a process and roughly time-ordered across processes. A request reserves
a block of `n` values for its `n` operations.

The OTel mapping is aligned with the LangSmith SDK's id mapping
(`trace_id = UUID`, `span_id = run_id[0..8]`), so a root run whose span
ids the SDK derived from its UUID collapses with its LangSmith-mode
self; non-root runs cannot, because a span id keeps only half of a run
id. The SDK's OTel mode (0.14.13) starts root spans with fresh OTel ids,
so its runs get ids of their own ([LangSmith compatibility 4.9](contracts/langsmith-compat.md#49-otel-mode)).

### 6.2 Run events and merge semantics

A run is a sequence of events appended to `run_events`. Event kinds:

| Kind | Produced by |
| --- | --- |
| `start` | LangSmith `POST /runs` and `post` operations (also when they carry `end_time`) |
| `update` | A LangSmith `PATCH /runs/{id}` or `patch` operation without `end_time` (the SDKs always set it, so this comes from other clients); late token usage or metadata |
| `end` | A LangSmith `PATCH /runs/{id}` or `patch` operation with `end_time` (every SDK patch); a completed OTel span is a single `end` event carrying every field |
| `heartbeat` | Reserved for long-running runs ([section 16.1](#161-ai-workers-and-multi-agent-traces)); carries the run identity and optionally a partial snapshot |

Every event carries the run identity (`workspace_id`, `project_id`, `trace_id`,
`run_id`) and the run's `start_time`, plus any subset of the run fields: `name`,
`run_type`, `parent_run_id`, `dotted_order`, `end_time`, `error`, `inputs`,
`outputs`, `events`, `extra`/`metadata`, `tags`, token counts, costs, model and
provider, `reference_example_id`, `thread_id`, OTel `attributes` and `links`.
A field that an event does not set is **null**, meaning "not provided".

**Merge rule:** the current value of each field is the value from the event
with the greatest merge key among the events where that field is not null
(field-level last-writer-wins; nulls never overwrite values). The merge key is
`(precedence, event_time, phase, seq, event_id)`: heartbeat snapshots rank
below every other event, an `end` beats a `start` at equal `event_time`, and
`event_id` (compared as bytes) breaks the remaining ties so the result is
deterministic ([data model 5.3](contracts/data-model.md#53-the-rule)).

- `event_time` is the producer's time for the event when the protocol has one
  (`start_time` for a start, `end_time` for an end, the span end time for a
  completed OTel span, the heartbeat time) and otherwise the server receive
  time; an event other than a start is never ordered before the run's start
  time.
- An end event normally has the latest `event_time`; a second end is ordered
  by its own `end_time`, so a correction to a later end time wins. Late
  updates after the end (token usage, metadata) apply normally; late
  heartbeat snapshots do not.
- The merge is commutative and idempotent: any delivery order, retry or replay
  of the same events produces the same state. This is property-tested.

Identity resolution: LangSmith operations carry `session_id`/`session_name`,
`trace_id` and `dotted_order` (whose last segment encodes the run's start time);
OTLP spans carry ids and start time. Events with a complete identity are stored
without any lookup, so out-of-order delivery across batches needs no
buffering. Only an update that omits its identity (a non-batched
`PATCH /runs/{id}`) is completed from a run-identity lookup (an in-process
cache, then ClickHouse); an unknown run is rejected with 404
([data model 3.1](contracts/data-model.md#31-run-identity)).

Clock skew: the ordering key is clamped to
`event_time = min(producer time, receive time + 5 minutes)`, so a producer
whose clock runs ahead cannot make later server-timestamped updates lose;
stored field values are never altered
([data model 5.2](contracts/data-model.md#52-event-time)).

**Open question:** whether `metadata` and `tags` merge per key (union / per-key
last-writer-wins) instead of as whole fields. v1 merges them as whole fields:
`RunTree` resends a non-empty `extra` whole, and both SDKs combine a post and
its patch as whole values. A patch with an empty `extra` provides nothing, and
some SDK paths send a partial `extra` that replaces the stored one
([langsmith compat 4.2](contracts/langsmith-compat.md#42-the-run-operation-wire-fields)).

### 6.3 Derived fields

| Field | Derivation |
| --- | --- |
| `status` | `error` if `error` is set; `success` if `end_time` is set; else `pending`. Later: `zombie` for heartbeat-enabled runs whose heartbeat is older than the project TTL |
| `latency_ms` | `end_time - start_time` in milliseconds, at least 0 |
| `is_root`, depth | `parent_run_id` is null; depth from `dotted_order` or the parent chain |
| `parent_missing` | Read time only, in `root_only` run listings: the run's parent is not stored, its trace has no root and received nothing for the settle window (2 minutes), so the listing, rules with the default filter and threads reach a killed agent's runs; the parent's arrival ends it ([ADR 0041](adr/0041-runs-whose-parent-never-arrived.md), [data model 5.7](contracts/data-model.md#runs-whose-parent-never-arrived)) |
| `thread_id` | First present of metadata `thread_id`, `session_id`, `conversation_id` (LangSmith's thread keys), OTel `session.id`, `gen_ai.conversation.id`, `langfuse.session.id` |
| Tokens | LangSmith `usage_metadata` / `extra` token fields, OTel `gen_ai.usage.*`, OpenInference `llm.token_count.*` |
| Cost | The cost the producer reported if any; else, for `llm` and `embedding` events with a model and token counts, computed at ingest from `model_prices` as of the event's receive time: the workspace's own rows win over global rows (built-in seed rows and `orrery admin sync-prices` imports from OpenRouter's public models API), cached in memory per process ([data model 9](contracts/data-model.md#9-tokens-and-cost)) |
| `first_received_at`, `last_received_at`, `first_event_time`, `last_event_time`, `last_heartbeat_at`, `last_heartbeat_received_at`, `event_count`, `has_start` | Aggregated from events; used by rule watermarks, live views and zombie detection ([data model 5.5](contracts/data-model.md#55-derived-fields)) |


Conflicting run identities use the deterministic start/receive-time/full-identity
selector in [the data model](contracts/data-model.md#55-derived-fields).
Trace rendering repairs cycles into a bounded spanning forest and exposes raw
and rendered parents plus anomaly flags; archived identities and edges remain
unchanged ([ADR 0025](adr/0025-run-identity-and-trace-forest.md)).

Feedback first-write identity survives tombstones and recreation. Writers use
bounded, ordered Postgres advisory locks across processes while preparing,
archiving and storing feedback. Mapping version 4 archives resolved companion
rows alongside raw LangSmith requests, freezing filing for replay without a
cross-store atomic transaction ([data model §10](contracts/data-model.md#10-feedback),
[ADR 0025](adr/0025-run-identity-and-trace-forest.md)).

### 6.4 ClickHouse layout

Implemented by the migrations in `crates/orrery-storage/migrations/` and
specified in [data model 5.6](contracts/data-model.md#56-implementation-in-clickhouse);
the physical keys are still validated with the workload benchmark before the
schema is called stable.

- **`run_events`** (`MergeTree`, append-only, sort key
  `(workspace_id, trace_id, run_id, event_time, seq)`): one row per event.
  Each payload field (`inputs`, `outputs`, `error`, `events`, `extra`,
  `serialized`) is a `Nullable(String)` column with JSON text: the full value
  when stored inline, the truncated preview when offloaded
  ([section 6.5](#65-payload-offload)), next to `<field>_ref` (the blob
  pointer, which encodes size and BLAKE3 hash; NULL when inline). Opaque JSON
  that is only stored and returned does not belong in ClickHouse's `JSON`
  type. `metadata` is a flattened `Map(LowCardinality(String), String)` index
  with bloom-filter skip indexes on keys and values; raw OTel attributes are
  kept as JSON text. Text indexes (ClickHouse 26.2+, verified on 26.8) cover
  the `inputs`, `outputs` and `error` text under a Unicode-aware search fold
  ([data model 4.3](contracts/data-model.md#43-full-text-search)). Because the table is
  sorted by trace, the parameterized view `trace_runs(workspace_id, trace_id)`
  merges a whole trace on read from one key range; it serves trace loads and
  run detail.
- **`runs`** (`AggregatingMergeTree`, fed by the `runs_mv` materialized view
  from `run_events`, sort key `(workspace_id, project_id, start_time,
  run_id)`): one logical row per run. Each field is an
  `argMaxIf(field, (event_time, seq, event_id), <provided>)` state, which
  implements the merge rule exactly; payloads are kept as 2,048-character
  previews only. The parameterized view `runs_merged(workspace_id)` finalizes
  with `argMaxIfMerge(...) ... GROUP BY` the run key, so parts that the
  background merge has not combined yet are merged on read; open runs are
  always visible. Status and `is_root` come from exact `has_error`,
  `has_end` and `has_parent` flags (`max` simple aggregates) rather than
  from merged values, which keeps stats, root-only lists and status
  filters cheap ([benchmarks](benchmarks.md#query-api-over-http)).
- **`feedback_v2`** (`ReplacingMergeTree(version, is_deleted)`, sort key
  `(workspace_id, project_id, run_start_time, run_id, id)`, partitioned by
  the month of `run_start_time`): feedback targets a run, a thread or a
  project, and is filed like the run it is about, so a project's feedback
  in a start-time range is one range of the primary key. Feedback that
  arrives before its run, naming neither project nor start time, is filed
  under the nil project and resolved through the run at read time
  ([data model 10](contracts/data-model.md#10-feedback)). Migration 0008
  replaced 0004's `feedback` table, sorted by run id, whose every feedback
  filter read the whole workspace's feedback.
- **`run_attachments`** (`ReplacingMergeTree`): one row per run and attachment
  name; the bytes are in the blob store.

Filters on merged values (status, latency, tokens, metadata) are applied after
the merge (`HAVING`), which is fine at v1 volumes. A list page is chosen by
merging only the columns its filter and order need, and the list columns
(previews, tags, metadata, usage) are merged for the page's keys alone
(late materialization; [benchmarks](benchmarks.md)). Full-text matches can come
from an older event whose value was later overwritten; this is rare (inputs and
outputs are usually set once) and accepted.

**Open question:** whether to add a "settled runs" table (runs that ended more
than a grace period ago, materialized once as plain columns) plus per-minute
rollups for stats, so most filters and dashboards avoid merge-on-read. This is
Langfuse v4's insight applied only to finished runs, keeping open runs on the
event path.

### 6.5 Payload offload

- At ingest, each of `inputs`, `outputs`, `events`, `extra`, `error` and
  `serialized` larger than **64 KiB** (serialized) is written to the blob
  store. The event row keeps
  a pointer, the size, a BLAKE3 hash and a truncated **preview** (default
  8 KiB, cut on a UTF-8 boundary, JSON unicode escapes normalized for search).
- Fields at or below the threshold are stored inline in full.
- Attachments (LangSmith multipart `attachment.*` parts) always go to the blob
  store; the run keeps name, content type, size and pointer.
- Blob keys are partitioned by workspace and date:
  `payloads/{workspace_id}/{yyyy}/{mm}/{dd}/{run_id}/{event_id}/{field}.json.zst`;
  the pointer format and the keys of attachments and example payloads are in
  [data model section 8](contracts/data-model.md#8-payloads-offload-and-archive).
- The UI and API return previews in lists and fetch full values on demand.
  A read checks that the pointer's key belongs to the caller's workspace,
  never decompresses more than the pointer's size (so a corrupt or hostile
  blob cannot exhaust memory) and verifies the size and BLAKE3 hash.
- Attachments stream in and out: up to 8 MiB is written with one request,
  larger uploads become multipart uploads of 8 MiB parts (four in flight),
  so an upload never has to fit in memory.
- **The `BlobStore` interface** is a concrete type in `orrery-blob` over
  `object_store`'s `ObjectStore` trait, which already abstracts the
  backends (local filesystem, S3 and S3-compatible services, memory for
  tests); `orrery-blob` adds the key layout, the offload format, the
  archive and URL signing. The local filesystem backend fsyncs every write
  (file and directory) before it returns, so acknowledged data survives a
  crash. The S3 backend uses orrery's own HTTP client (hyper with rustls on
  ring and the operating system's root certificates, like the Postgres
  driver) instead of `object_store`'s reqwest client, whose rustls setup
  adds aws-lc-rs and a platform verifier that depends (on some targets) on
  `webpki-root-certs`, licensed CDLA-Permissive-2.0 and so refused by the
  license policy ([ADR 0009](adr/0009-dependency-license-policy-and-private-first-repo.md),
  [ADR 0011](adr/0011-license-exceptions-and-automated-license-checks.md));
  retries (5 within 30 s), request signing and credentials stay with
  `object_store`.

**Open question:** content-addressed blob storage (deduplicating repeated
system prompts and chat histories by BLAKE3). The hash is recorded from day
one so this can be introduced later; it complicates retention (reference
tracking), and no reviewed vendor documents doing it.

### 6.6 Raw event archive and replay

Every raw ingested request (LangSmith JSON or multipart body, OTLP protobuf or
JSON), and every other write that reaches ClickHouse (feedback writes and
deletes through either API, annotation-queue submissions), is archived append-only in the blob
store **before**
it is acknowledged ([data model 8.4](contracts/data-model.md#84-raw-event-archive)).

- Segments are written by the group commit:
  `archive/v1/{workspace_id}/{yyyy}/{mm}/{dd}/{hh}/{node}-{segment_uuid}.seg.zst`.
  The archive writer (`orrery-blob`) collects the records of concurrent
  requests and flushes a group at 8 MiB, 10,000 records or 250 ms after its
  first record (the `ORRERY_WRITER_*` tuning), as one segment per workspace
  and receive hour, written in parallel. A request's append returns once
  its segment is stored; a failed segment fails only its own records.
  Queued records hold a byte budget, so a full buffer makes ingest wait or
  answer 429/503.
- **Durability.** Each segment is written once, under a fresh UUIDv7 key,
  with one atomic put (a staged file renamed into place and fsynced on the
  local filesystem, one PUT on S3), so it is never partially visible; only
  the offline scrub replaces a segment ([ADR 0034](adr/0034-personal-data-redaction-and-erasure.md)),
  after decoding and comparing both versions. A crash loses only records that were not
  acknowledged, which the clients retry; shutdown writes every queued
  record first.
- A segment is a zstd-compressed sequence of length-prefixed records. Each
  record is a JSON envelope (archive format version, `request_id`, receive
  time, workspace, protocol, content type and encoding, the `seq` block
  assigned to the request) followed by the raw body bytes as received.
  Credentials (`x-api-key`, `Authorization`) are never archived.
- `orrery replay` reads a workspace's segments in key order (receive hour,
  node, time) and places each record, one at a time, through the same
  decoding, placement, pricing, offload and writes, with the request id,
  receive time and `seq` block of its envelope, and without archiving it
  again; a create answered 409 when received is dropped again, and
  updates waiting for their run's project are resolved by receive time.
  So replay reproduces identical events, feedback rows (stamped with the
  request's receive time and `seq`) and costs (prices as of the receive
  time): rebuilding ClickHouse, backfilling a new schema, or loading a
  different engine all use this path. Tested end to end: requests of both
  protocols ingested over HTTP, replayed into a fresh database, read back
  equal field for field. Feedback changes of either API replay to the
  same rows; deletions are tombstones outside the archive
  (`tombstones/v1/`), read before a replay (ADR 0034): a replay drops the
  operations of tombstoned traces. Projects are resolved through the metadata store
  as it is at replay time, read-only: a record naming a project deleted since
  is refused, with every update of a run whose create was refused, and a
  name no project held by then drops its operation
  ([data model 8.4](contracts/data-model.md#84-raw-event-archive)). A replay is in
  place (`--allow-existing`: each record removes exactly its recorded
  `redacted_keys`, so rows do not change) or into fresh tables (the default:
  each record also loses the current effective redaction set, and payloads
  go under `replays/{replay_id}/`). A record's writes join the group commit
  without being waited for; every read of the trace store and every record
  with feedback waits for the writes in flight, so it sees the records before
  it. Into a database that held none of the workspace's events, a run the
  replay never wrote is not looked up. Workspaces replay `--parallel` at a time
  (default 4), each in archive order
  ([ADR 0042](adr/0042-parallel-batched-archive-replay.md)): B-03 replayed
  1,053.8 records a second at 20,000 events, 24.0 before.
- Retried requests are archived again under a new `request_id`; their events
  duplicate field values that merge idempotently.

**Open question:** per-workspace segments produce many small objects in a
multi-tenant deployment; shared segments with a per-workspace index may be
needed for SaaS.

### 6.7 Threads

A thread is the set of turns in a project that share a `thread_id`
([section 6.3](#63-derived-fields)): its root runs and the heads of its rootless
traces ([data model 7](contracts/data-model.md#7-threads)). The threads view
groups turns by `thread_id`: first and last activity, turn count, total tokens
and cost, error count, and feedback. Threads need no separate table; the query
groups the merged `runs` state, and rootless turns come from reading those
traces whole.

### 6.8 Feedback

LangSmith-shaped: `run_id`, `trace_id`, `key`, `score` (number or boolean),
`value` (any JSON value), `comment`, `correction` (JSON), `feedback_source`
(`type` = `api`, `model` or `app`; `app` is human feedback from the UI, with the
user and, for annotation queues, the queue id in metadata), `source_run_id` (the
evaluator run that produced it; the SDK sends it as
`feedback_source.metadata.__run.run_id`), `created_at`, `modified_at`. orrery adds
thread-targeted feedback for annotation queues. Feedback configurations (key
type, score range, categories) live in Postgres; feedback on a key with a
config must fit it (LangSmith's rule; refused otherwise, never stored with a
flag), and the first feedback of a key that carries a config sets it. Feedback
stats (count, mean score, value distribution, errors and comments per key)
are aggregated in ClickHouse and joined into runs tables (lists, details,
LangSmith run reads), thread tables, project stats and LangSmith sessions,
and experiment aggregates and comparisons. Runs filter by feedback (a key, a score
condition, a value) in both APIs. Single feedback changes (LangSmith's
`/feedback`, orrery's `/api/v1/feedback`) go through one writer that checks,
archives and stores them; the processes that serve the API serve both.

Annotation queues use expiring reviewer reservations and serialized
submissions ([ADR 0018](adr/0018-annotation-queue-reservations-and-reviews.md)).
The queue row is locked before an item, including when renewing a reviewer's
existing reservation. Submission validates the complete review before writing
feedback with deterministic ids, then records completion; a retry can repair a
failure between the trace and metadata stores. Reviewer names are supplied
identities until user accounts exist, with the authenticated caller recorded
separately. Deleting a queue removes its rubric and items, preserving feedback.
Review validation reuses the held metadata connection, with shared locks on the rubric's configs;
it does not acquire a second pool connection or a local feedback stripe lock.
Optional copying into a dataset happens after the review commits. Copies have
stable ids per queue item and destination, so retries cannot duplicate examples;
a copy failure leaves the review completed and can be retried. Run filters add
at most 1,000 items per request in pages of at most 200. No reservation sweeper
is needed: database time determines expiration when reserving or submitting.

### 6.9 Datasets, examples and experiments

- **Datasets** (Postgres): name, description, data type, optional input and
  output JSON schemas (stored, not enforced yet:
  [ADR 0012](adr/0012-dataset-schemas-are-stored-not-enforced-yet.md)).
- **Versions:** every write to a dataset bumps its version (a monotonic integer
  with a timestamp). Example rows are immutable revisions with
  `[version_from, version_to)`; reading "as of" version or time `V` selects the
  revisions valid at `V`. Named tags point at versions. This matches the SDK's
  `as_of` reads.
- **Examples:** inputs, reference outputs, metadata, splits, optional
  `source_run_id` when created from a run. Example payloads over 64 KiB are
  offloaded like run payloads.
- **Experiments:** a project with `reference_dataset_id` and the dataset
  version used; its root runs carry `reference_example_id`. Comparison joins
  runs and feedback per example across experiments.
- **Experiments as built.** The LangSmith SDK creates them (`POST
  /sessions` with a live dataset: the dataset's latest version is
  recorded) and ends them with a PATCH that sets
  `extra.metadata.dataset_version`, which re-resolves the version and
  records `extra.__progress.ended_at`; their status (running or
  finished) is derived from that mark, open root runs and the server
  receive time of their last run event ([data model
  11](contracts/data-model.md#11-datasets-examples-and-experiments)).
  The trace store computes their aggregates (one merge of their runs,
  grouped by experiment, plus the feedback joined to their root runs) and
  comparison pages (example ids in byte order with each experiment's
  earliest root runs, from one merge; those runs' state, rollups and
  feedback are then read by trace, so a page costs the same wherever its
  runs lie in time). The merges read `runs FINAL` up to
  `ReadLimits::final_merge_rows` stored rows and group in key order
  above it ([benchmarks](benchmarks.md#experiments): a comparison page
  of 5 experiments of 10,000 examples with two repetitions takes 120 ms
  p50). Example previews come from Postgres at the newest of the
  compared experiments' versions (`orrery-api`'s `v1::experiments`).
- **As built.** A write (a LangSmith multipart or legacy JSON request, an
  orrery API create, update or delete) is one Postgres transaction: the
  dataset's row is locked, so its writes are serialized; the request's
  example ids are checked against the workspace's examples (409 for a
  live or another dataset's id, a reopen for a deleted one of the same
  dataset); the version gets the commit time cut to milliseconds and
  strictly after the previous one; revisions are closed and opened in
  bulk; the dataset's example and split counts are adjusted. Inputs,
  outputs and attachments go to the blob store before the transaction,
  under the request's upload id, and are deleted when it fails. Lists
  read a page's keys from an index in list order (newest first) before
  its rows, at any version ([benchmarks](benchmarks.md#datasets-and-examples)).
  The LangSmith and orrery handlers share one service
  (`orrery-api`'s `datasets` module) on `orrery-meta`'s `Datasets` and
  `Examples` repositories.

### 6.10 Postgres schema overview

| Table | Purpose |
| --- | --- |
| `organizations`, `workspaces` | Tenancy hierarchy; the first organization and the first workspace of each organization are the defaults (`is_default`) |
| `projects` | Tracing projects and experiments (`kind`, `reference_dataset_id`, heartbeat TTL later) |
| `api_keys` | Workspace-scoped keys: id, prefix, SHA-256 of the secret, created/last used/revoked |
| `worker_tokens` | Worker fleets' tokens for the worker API: id, name, prefix, SHA-256 of the secret, created/last used/revoked; no workspace |
| `workspace_keys` | Wrapped per-workspace data-encryption keys |
| `provider_credentials` | BYOK provider config and encrypted secret |
| `datasets`, `dataset_versions`, `dataset_version_tags`, `examples`, `example_revisions` | Versioned datasets |
| `evaluators`, `evaluator_rules` | Evaluator definitions; online/offline rules with filter, sampling rate and watermark |
| `annotation_queues`, `annotation_queue_rubric_items`, `annotation_queue_items` | Queues, rubrics and items (run or thread), expiring reviewer reservations and review status |
| `agent_replays` | Edited steps of a trace that an agent is run again from ([ADR 0045](adr/0045-replay-an-agent-from-an-edited-step.md)); gone with the trace |
| `feedback_configs`, `model_prices` | Feedback key definitions; model price table |
| `jobs`, `job_groups`, `rate_limit_buckets` | The job queue ([section 9](#9-job-queue-rate-limiting-and-fairness)) |

All Postgres migrations, the job queue's tables included, are one sqlx
migration sequence in `crates/orrery-meta/migrations/` (`orrery-queue` owns the
queue logic, not its DDL); ClickHouse migrations are owned by `orrery-storage`.
An applied migration is never edited or renumbered. The one renumbering in main's
history (its 0025, which scans a rule's ties again, became 0037 in the merge of
5f27573e) is adopted by `orrery_meta::migrate`: a database that records it as 25
with that SQL's checksum has the row moved to 37 before sqlx runs, so the stores
main migrated from 2c71629e to 1dc63e75 upgrade (`RENUMBERED_MIGRATIONS`).
Tenant rows reference each other through composite `(id, workspace_id)`
foreign keys ([data model section 12](contracts/data-model.md#12-postgres-schema)).

`orrery-meta` exposes one repository per table group on a `MetaStore`
(organizations, workspaces, projects, API keys, feedback configs, model
prices, datasets, examples so far); every tenant-owned
read and write takes a `WorkspaceScope`. Queries are checked at run time,
not with sqlx's `query!` macros: those need a database, or offline query
data regenerated with `sqlx-cli` after every query or migration change, to
build, while `just check` and CI's check job run without containers.
Instead every statement is executed by the integration tests against the
real schema, which also covers constraints, triggers and row semantics that
compile-time checks cannot. SQL text is always a `&'static str` (sqlx 0.9
refuses other strings without an explicit `AssertSqlSafe`) and every value
a bind parameter. sqlx uses rustls with ring and the system's root
certificates (`tls-rustls-ring-native-roots`), avoiding the
CDLA-Permissive-2.0 `webpki-roots`.

## 7. Tenancy and auth

Local-mode HTTP must validate request authority before processing bodies, including
on a dedicated metrics listener ([ADR 0021](adr/0021-local-http-admission.md)).
Only the listener's loopback address and `localhost` at its exact port, plus the
explicit `ORRERY_PUBLIC_URL` authority, are admitted. HTTP/1 requires exactly one
valid Host; HTTP/2 may use its authority, with any Host agreeing. A supplied
Origin must be the listener's HTTP origin, the configured public origin, or an
entry in `ORRERY_HTTP_ALLOWED_ORIGINS` (comma-separated HTTP(S) origins). Missing
Origin permits native SDK calls; `null`, duplicate and other origins receive
403, even with an API key. Invalid or unconfigured authority also receives 403.
Forwarded headers never establish authority or a trusted URL base. Configuring
a public URL does not disable actual request-authority validation. These are
admission checks, not a promise to enable cross-origin browser access with CORS.
API-key mode has no such gate, so its links never use the request's authority
([ADR 0029](adr/0029-attachment-url-origin-outside-local-mode.md)).


- **Hierarchy:** organization > workspaces > projects. Every metadata row
  belongs to a workspace (directly or through its parent); every ClickHouse
  sort key starts with `workspace_id`; blob keys start with the workspace.
- **API keys** are scoped to one workspace and sent as `x-api-key` (what the
  LangSmith SDK sends) or, on `/api/v1` and the OTLP endpoints,
  `Authorization: Bearer`. The other `/langsmith` routes answer a Bearer token
  with 401, as LangSmith's own OAuth profiles are not supported
  ([LangSmith compatibility 2.1](contracts/langsmith-compat.md#21-headers-the-sdks-send)).
  Format `orr_<key_id>_<secret>`: `orr_` and 12 random base32 characters
  (60 bits, the public prefix, which makes leaked keys easy to scan for and
  selects the row), then 32 random bytes in base64url. Only a SHA-256 hash of
  the secret is stored; the key is shown once at creation. One SHA-256 is
  enough because the secret has 256 bits of entropy: it cannot be
  brute-forced from its hash, and a slow password hash (Argon2, bcrypt)
  would only add latency to every request without adding security (those
  protect low-entropy, human-chosen passwords; a pepper adds nothing for the
  same reason). The stored hash is compared in constant time, before
  revocation and expiry are looked at, so a caller without the secret
  learns nothing about the key.
- **Key roles** ([ADR 0034](adr/0034-personal-data-redaction-and-erasure.md)):
  a key is a `member` (the default) or an `admin`. Destructive operations
  need an admin principal: an `admin` key or the local user. Any key of a
  workspace creates and revokes member keys; only an admin principal creates
  or revokes an admin key, so a member key cannot raise itself. Job keys are
  never admins and manage no keys. Keys created before roles existed are
  members. The key `ORRERY_BOOTSTRAP_API_KEY` registers when it creates the
  first tenant is an admin, and so is a key from `orrery admin
  create-api-key --key-role admin`.
- **Key lookups are cached** per process by prefix for 10 seconds (records
  only, never presented keys, so a wrong secret is still refused), keeping
  Postgres off the ingest hot path. The process that revokes a key (or
  changes its expiry) forgets it at once, and every other process when
  the notification of migration 0013's trigger arrives (`orrery_cache`:
  `api_key:<prefix>`, `worker_token:<prefix>` for worker tokens), within
  milliseconds; only a missed notification lets a revoked key work for up
  to the 10 seconds, and a listener that reconnects forgets every cached
  record. A key's `last_used_at` is written in the
  background at most once a minute per process. An unreachable Postgres is
  answered with 503 (retryable), never 401.
- **Scope enforcement:** authentication yields a `WorkspaceScope` value, and the
  storage and metadata APIs require it as a parameter, so an unscoped query does
  not compile. Handlers in `orrery-api` take the authenticated `Tenant` as an
  argument (an axum extractor that rejects the request before the handler
  runs) and pass its scope on; minting a scope anywhere else in that crate
  is a clippy error (`disallowed-methods` in `crates/orrery-api/clippy.toml`)
  unless explicitly allowed, which only authentication and the signed
  attachment download do. Integration tests check that one workspace cannot
  read another's data.
- **Workspace headers:** `/api/v1` reads `X-Workspace-Id`, the LangSmith
  routes `X-Tenant-Id` (what the SDKs send when `LANGSMITH_WORKSPACE_ID` is
  set). With a key, a header naming another workspace than the key's is 403;
  a value that is not a UUID is 400 on `/api/v1` and 403 on `/langsmith`
  (which never answers 400 or 404 for it).
- **Local mode** (`ORRERY_AUTH=local`, only allowed when listening on
  loopback): requests without a key act in the default organization and
  workspace created on first start: the first organization ever created and
  its first workspace, however they were created (database triggers mark
  them). The workspace header selects another workspace of the default
  organization (403 for any other). Keys still work and are still checked.
- **Default project:** every workspace has a tracing project named `default`,
  created with the workspace by a database trigger, however the workspace is
  created. Runs without a project go to it, and the LangSmith SDKs need at
  least one project to learn the tenant id (`GET /sessions?limit=1`).
- **Bootstrap outside local mode:** local mode is loopback-only, so a
  deployment that listens on `0.0.0.0` (Docker, EKS) gets its first
  organization, workspace and key from `orrery admin create-organization`,
  `create-workspace` and `create-api-key` (run inside the deployment, against
  Postgres; [section 4](#configuration)), or from `ORRERY_BOOTSTRAP_API_KEY`
  at first start: when no organization exists, startup creates a `default`
  organization and workspace and registers the key, under a transaction-wide
  advisory lock, so replicas starting together create one tenant. Once any
  organization exists the setting is ignored, so it can stay set. Further keys
  of a workspace are created through `POST /api/v1/api-keys` with an existing
  key of that workspace. `POST /api/v1/workspaces` is local-mode only in v1:
  API keys are workspace-scoped and there is no organization-level principal
  until users and SSO arrive.
- **Worker API** ([ADR 0014](adr/0014-worker-tokens-and-lease-bound-job-keys.md)):
  the Python worker authenticates to `/api/v1/worker/jobs/...` with a
  **worker token** (`orrw_<12 base32>_<secret>`, stored as a prefix and a
  SHA-256 like API keys, created, listed and revoked with `orrery admin`;
  local mode mints an ephemeral one for its supervised worker), which is
  accepted nowhere else. Each leased job comes with a **job key**
  (`orrj_<job id>_<attempt>_<secret>`): its secret's SHA-256 is stored on
  the job row by the lease and checked there on every use, so it works
  only in the job's workspace, only while that lease (job and attempt) is
  current, and only for what the job's stored **grants** allow (reading
  its run and example, writing its own trace into its project, its
  deterministic feedback, the LLM proxy with its credential and model);
  every other endpoint refuses job keys with 403 before reading anything.
  All LangSmith tenant-data reads refuse job keys with 403; named-resource
  read grants apply only to the native API allowlist.
  So the worker acts for one workspace at a time and never holds a
  cross-tenant credential ([api/openapi.yaml](../api/openapi.yaml), "Job
  keys").
- **UI:** local mode needs no login. **Open question:** UI authentication
  outside local mode before SSO. Proposed for v1: an API-key login exchanged for
  an HttpOnly session cookie; a real user model arrives with SSO.

## 8. BYOK credential encryption

Credential creation/rotation, connection tests (including worker enqueue), and
proxy secret use require a configured master key. Its absence is 503
`unavailable`, with no `Retry-After`: restoration is operator-controlled. A
stored credential whose data key is shredded or cannot be unwrapped is 422.
Failure precedes secret writes, test-job enqueue and provider calls. Metadata
reads and credential deletion remain available without the key.


Provider credentials (for example an OpenRouter API key) are encrypted at rest
with an AES-256-GCM envelope ([ADR 0007](adr/0007-byok-and-a-thin-openai-compatible-llm-adapter.md)):

1. **Master key:** `ORRERY_MASTER_KEY`, 32 random bytes (base64), with a key id
   so it can be rotated (derived from the key: `local-` and the first 16
   hex digits of `SHA-256("orrery/master-key-id/v1" ‖ key)`). orrery
   refuses to decrypt or store credentials without it. A rotation sets
   the new key as `ORRERY_MASTER_KEY` and the old one in
   `ORRERY_PREVIOUS_MASTER_KEYS` (still read, never used to wrap), runs
   `orrery admin rotate-master-key`, which rewraps every data key under
   the new key in batches, then drops the old key.
2. **Per-workspace data key (DEK):** 32 random bytes generated when the
   workspace stores its first credential, wrapped with the master key
   (AES-256-GCM, random 96-bit nonce, associated data =
   `orrery/dek/v1 ‖ workspace_id`) and stored in `workspace_keys`.
3. **Secret:** encrypted with the workspace DEK (AES-256-GCM, random 96-bit
   nonce, associated data =
   `orrery/provider-credential/v1 ‖ workspace_id ‖ credential_id`), so a
   ciphertext cannot be moved to another row or workspace.

- Decryption happens only in the `api` role, only in the **LLM proxy**
  ([ADR 0013](adr/0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md))
  for a job whose lease is current and whose grants name that credential,
  for an explicit "test connection" action, or for one chat completion a
  person asks for (`POST /provider-credentials/{id}/chat`,
  [ADR 0044](adr/0044-a-person-can-run-one-model-call-again.md)). The plaintext key never
  leaves the Rust process: the worker calls
  `POST /api/v1/worker/llm/chat/completions` with its job key, and orrery
  adds the provider's `Authorization` header itself. Plaintext is held in
  zeroized buffers and is never logged, returned by read endpoints,
  archived or traced. Read endpoints show only name, provider, base URL,
  model, extra headers, rate limits and timestamps. A stored secret goes
  only to the origin it was entered for: an update that moves the base URL
  to another origin (scheme, host or port) must send the secret again
  (400 naming `api_key` otherwise), so whoever may edit a credential cannot
  send its secret to a server of their own; another path of the same origin
  keeps it.
- **The proxy as built** (`orrery-api`'s `v1::proxy`, `orrery-llm`):
  the job key must carry an LLM grant; the request is a JSON object of at
  most 4 MiB with messages, `stream` absent or false, and the job's model
  (filled in when absent); the call is reserved in the credential's
  buckets (the lease's reservation first, [section 9](#9-job-queue-rate-limiting-and-fairness));
  the secret is decrypted for this call only; the provider's 2xx JSON is
  answered as is (`Cache-Control: no-store`) and its usage settles the
  buckets and is added to the job. A provider 429 is answered 429 with
  its `Retry-After` (5 s when it names none), 5xx and unreachable
  providers 502, timeouts 504, other 4xx, an egress refusal or an
  undecryptable secret 422 with the provider's status in the details,
  never its body. Log lines carry the job, the status, the latency and
  the token counts; a test captures every log line at trace level, the
  metrics, the jobs and the blob store's files and finds the key in none.
- **Egress policy:** a base URL is `https://` (`http://` only in local
  mode, for a host of the operator allowlist `ORRERY_LLM_ALLOWED_HOSTS`);
  every address its host resolves to is checked before connecting
  (loopback, private, link-local, carrier-grade NAT, metadata,
  documentation, multicast and reserved ranges are refused unless the
  host is allowlisted), the connection goes to the checked address, and
  redirects are never followed. Calls have connect and total timeouts and
  a response size cap; `stream` is refused.
- **Crypto-shredding:** `orrery admin shred-workspace-keys` overwrites and
  retires a workspace's wrapped DEKs, so no secret stored under them can
  be decrypted again with any master key; the credentials stay, unusable
  (the proxy answers 422) until their secret is stored again, under a new
  DEK. Deleting a workspace deletes its keys and credentials with it. A shred
  also writes a tombstone before it is acknowledged, and the worker's reconcile
  re-shreds keys created before it after a restore, never later ones
  ([ADR 0034](adr/0034-personal-data-redaction-and-erasure.md)).
- **As built** (`orrery_core::crypto`, `orrery-meta`'s
  `ProviderCredentials`): RustCrypto `aes-gcm` with zeroized key
  schedules for both layers; the workspace's DEK is created with its first
  credential (concurrent first credentials agree on one through the
  partial unique index on the active key); a new secret (rotation) is
  sealed under the workspace's active DEK; reads never decrypt, and only
  `ProviderCredentials::decrypt` does, for one call. Tests check that no
  row holds the plaintext, that a ciphertext moved to another credential
  or workspace fails to decrypt, rotation and shredding.
- **KMS later:** the wrapping step sits behind a `KeyWrapper` trait. An AWS KMS
  implementation wraps DEKs with a shared CMK and encryption context
  `workspace_id` (per-workspace or customer-managed CMKs as a premium option).
  Rotation rewraps DEKs; secrets need no re-encryption.

Resolved: evaluator and runner LLM calls go through the orrery-side proxy
above, so plaintext keys never leave the Rust process
([ADR 0013](adr/0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md)).

### Outbound TLS trust

Blob and LLM HTTP clients share lazy system trust: constructing a client or
using plain HTTP must not read platform certificates. HTTPS loads roots on
the blocking pool, serializes reads across clients and caches only success.
Failures reject the connection and can be retried; certificate verification
remains mandatory ([ADR 0019](adr/0019-lazy-system-trust-for-outbound-http.md)).

Canonical payload representation follows
[ADR 0024](adr/0024-lossless-json-number-tokens.md): structural JSON normalization
preserves every valid numeric token. Mapping version 2 uses this policy;
historical version 1 replay retains its original number conversion.
[ADR 0036](adr/0036-number-fidelity-by-store.md) states the rule by store:
customer JSON held as text keeps its tokens on every read, an OTLP double is
its shortest round-trip text, a reported OTLP cost keeps its source number
from mapping 6, jsonb holds nearest binary64 values, and derived text is
lexical.

## 9. Job queue, rate limiting and fairness

Terminal-job detail is retained for 30 days by default. Thereafter a bounded
hourly compactor may remove it: detail lookup returns 404 and manual retry 409,
while a compact receipt preserves the workspace-scoped idempotency key, original
job ID, outcome, aggregate usage and immutable provenance until workspace erasure.
Re-enqueue returns that identity without execution. Active jobs are never
compacted. A job of an experiment runner becomes eligible only once that runner
is no longer running and its own `finished_at` is also before the cutoff, so an
experiment that outlives the retention period keeps its failures retryable for a
full retention period after it ends. The horizon bounds job detail only. See
[ADR 0023](adr/0023-terminal-job-retention.md) and
[ADR 0033](adr/0033-compact-terminal-jobs-by-default.md) for cutoff, pin and
rollout rules.
`ORRERY_JOB_RETENTION_DAYS` extends retention (1–36500, default 30).
`ORRERY_JOB_COMPACTION_ENABLED` defaults to false until the gates of ADR 0033
pass and S-06 has run; neither the 30M-row runs, the remedies a failed gate
calls for, nor the S-06 driver exist yet
([benchmarks](benchmarks.md#seeded-retention-horizon-2026-11-07)). Setting
it true compacts at boot and removes detail past the horizon for good; false
holds compaction per process, so a hold is set on every `worker` and `all`
process before boot. One process
at a time runs compaction: the worker/all process that takes a Postgres advisory
lock keeps it between its hourly runs and runs them while it lives, and the
others skip theirs, so apart from a handover compaction takes at most 30
minutes of each hour however many processes run. A leader that loses the lock's connection takes the lock
again or stops leading. A run compacts passes
of at most 500 rows until a pass finds fewer, compacts none, or 30 minutes are
spent. A job that cannot be compacted is skipped and logged, so it cannot hold
back the jobs after it, and the run ends as `error`. A backlog that outgrows
the 30 minutes extends actual retention and shows in
`queue_compaction_backlog`. Every run logs its outcome, cutoff, rows compacted,
duration and remaining backlog, and counts in `queue_compaction_runs_total`; a
held run (compaction disabled) still samples the backlog, so a hold or a failure
never reads as an empty queue (section 15). Startup logs the retention period
and whether compaction is enabled.

Dependency deletion follows the eighteen outcomes in
[data model 12.1](contracts/data-model.md#121-deletion-fences-and-retained-history)
and [ADR 0022](adr/0022-dependency-deletion-fences.md). Postgres fences new
admission and makes queued cancellation durable before deletion is acknowledged;
metadata tombstones do not erase trace or blob history. Leases may finish only
while their pinned input and permitted output target survive.

The queue lives in Postgres and is implemented in Rust (`orrery-queue`); Python
workers reach it only through the worker API ([ADR 0004](adr/0004-postgres-for-metadata-and-the-job-queue.md)). Semantics follow
Hatchet: keyed rate limits with token-weighted units, round-robin fairness
across groups, retries that honor `Retry-After`, idempotent results.

**`jobs` table** (`crates/orrery-meta/migrations/0004_job_queue.sql` and
`0010_job_leases.sql`):
`id`, `workspace_id`, `kind` (`evaluate_run`, `run_experiment_target`,
`credential_check`, ...), `payload` (JSON), `grants` (what its job key
allows, [ADR 0014](adr/0014-worker-tokens-and-lease-bound-job-keys.md)),
`status` (`queued`, `leased`, `succeeded`, `failed`, `cancelled`),
`priority`, `fairness_key` (references `job_groups`), `rate_limit_keys`,
`estimated_units`, `attempts`, `max_attempts`, `run_after`, `locked_by`,
`locked_until`, `lease_key_sha256` (the current lease's job key),
`lease_reserved` and `lease_call_open` (a call of the lease uses its
reservation), `idempotency_key` (unique per workspace), `last_error`,
`result`, the usage of its LLM calls (`prompt_tokens`,
`completion_tokens`, `llm_calls`), `rule_id`, `experiment_id`, timestamps.

`orrery-queue` (built: `JobQueue` over the metadata store's pool) is the
only code that issues these statements; its integration tests run every
one of them against real Postgres (`crates/orrery-queue/tests/queue.rs`).
Enqueueing is one `INSERT ... SELECT FROM unnest(...) ON CONFLICT
(workspace_id, idempotency_key) DO NOTHING` per call (up to 10,000 jobs,
returning existing ids for taken keys), after upserting the jobs' groups
and their rate-limit buckets with the latest limits of their credentials,
and can join the caller's transaction (`enqueue_with`).

**Lease (one transaction):** only job rows are locked with `SKIP LOCKED`;
a group row is never held for the transaction, so concurrent leases of one
busy workspace run in parallel (holding the group row made 96% of the
leases of a single-tenant backlog come back empty).

1. Read, without locking, the fairness groups that have eligible work,
   ordered by `last_leased_at` (round-robin). The group is the workspace, so
   one workspace's backfill cannot starve another's online rules.
2. Walk those groups in order: from each, lock up to the remaining `n`
   eligible jobs with `FOR UPDATE SKIP LOCKED`, in priority class
   (interactive and online, then experiments, then backfills) and age
   order, and debit each job's rate-limit buckets (`rate_limit_buckets`:
   capacity, refill rate, current tokens). Keys are per credential
   (requests per minute) and per credential and model (tokens per minute,
   debited with the job's estimated tokens). A job whose bucket is empty
   gets `run_after` set to the refill time, together with up to 500 queued
   jobs of its group on the same buckets (they could not run before it),
   and is skipped. Buckets are locked in key order, and once the lease
   holds some it locks more only with `SKIP LOCKED` (a job whose bucket
   another lease holds is left for later), so leases never deadlock. Fall
   through to the next group while fewer than `n` jobs are taken: a
   throttled workspace never holds up the others.
3. Mark the leased jobs `leased` with `locked_by` and `locked_until`; bump
   `job_groups.last_leased_at` of the groups used or throttled, skipping a
   group row that another lease is bumping at that moment, so the bump
   never blocks.

The migration header in `crates/orrery-meta/migrations/0004_job_queue.sql`
has the statements; `postgres_schema.rs` runs them with eight concurrent
workers draining one tenant's backlog (no empty lease, every job leased
once) and checks the round-robin between tenants.

**Lifecycle:** each lease generates a fresh job key per job and stores
its secret's SHA-256 with the lease. Workers extend leases with heartbeats;
heartbeats, completions and failures are fenced by the lease's holder
(the worker token and the worker's id) and attempt number, so a call of an
expired attempt changes nothing (409). The reaper (`JobQueue::reap`, safe
to run in every process at once; the `worker` and `all` roles run it every
5 s, pass after pass while a pass fills its batch of 500) requeues expired
leases after the backoff of their attempt, or fails jobs without attempts
left. Failures retry
with exponential backoff (1 s doubling to 15 minutes, equal jitter),
honoring a provider `Retry-After` reported by the worker (at most an
hour); a non-retryable error or exhausted `max_attempts` marks the job
`failed`, visible in the API for manual retry, which queues it again with
three more attempts than it has made (attempt numbers never repeat, so
fencing holds). Users cancel `queued` and `leased` jobs; a cancelled
lease's key stops working at once.

**Attempts are the job's own** ([ADR 0039](adr/0039-attempts-are-consumed-only-by-a-jobs-own-failures.md)):
`attempts` is the lease epoch (every lease, never decreasing, the fence);
`requeues` counts the leases that ended because orrery could not answer,
and only `attempts - requeues` (`charged_attempts`) counts against
`max_attempts`. A worker reports such an ending with `cause:
orrery_unavailable` (orrery answered 503 or 429, timed out or was
unreachable); the reaper treats an expired lease last renewed before
Postgres last started the same way. Either requeues the job after 1 s
doubling to 60 s (equal jitter, at least orrery's `Retry-After`) without
consuming an attempt, until the job is older than `max_job_age` (a day),
when it fails with an age-deadline error.

**Rate-limit accounting:** a lease takes one call's worth from each of
a job's buckets (one request; `estimated_units` tokens) and marks the
job `lease_reserved`. The job's first call through the LLM proxy uses
that reservation; later calls of the lease reserve again (or are refused
with the time until the bucket refills). After each call the token
buckets are corrected by the reservation minus the provider's reported
usage (a call that never reached the provider gives everything back),
and the usage is added to the job. A lease that ends with its
reservation unused (completion, failure, cancellation, expiry) gives it
back in the same transaction. The first call's reservation stays the
lease's (`lease_reserved`) until that call settles, so a proxy that dies
between the provider's answer and the settlement (chaos C-OR-02) loses
only the correction: the lease's end returns the reservation, and a
settlement that arrives after it debits what the call used. Only one call
at a time uses it (`lease_call_open`, migration 0040): a call made while
the first is still open reserves again, as a later call does.

**Waiting:** the lease long-polls (up to 20 s). A trigger on `jobs`
notifies `orrery_jobs` with the job's kind whenever a job becomes
eligible now (enqueued, retried); every process listens
(`orrery_meta::Notifications`, one connection of the pool) and wakes its
waiting leases. A lease that found nothing sleeps until the next
notification, the earliest `run_after` of a deferred job of its kinds,
or the polling fallback (5 s), whichever comes first. Closing the queue
at shutdown ends every long poll at once.

Hot bucket rows serialize leases per provider key. This is acceptable at v1
volumes and is the first thing to revisit at SaaS scale.

**Priority classes stay strict (decided).** Priority classes are strict
inside a group, so a steady stream of online-rule jobs that keeps the
workers busy delays that workspace's experiment and backfill jobs for as
long as it lasts (other workspaces are unaffected: fairness is between
groups). Aging (ordering by `run_after` plus an offset per class) bounds
that wait but lets a large experiment burst, once aged, delay new online
jobs; weighted shares per class avoid both but complicate the lease. v1
keeps strict classes, and the starvation is measured rather than
designed away ([benchmarks](benchmarks.md#job-queue): an interactive
backlog that outgrew 8 workers for 10 s held the same workspace's
backfill jobs for 41 s, until it drained, while another workspace's
backfill jobs were done within 0.3 s); a policy change is a new ADR
backed by such measurements.

## 10. Evaluators

| Kind | Configuration | Execution |
| --- | --- | --- |
| LLM-as-judge | Prompt template (variables from run inputs, outputs, reference outputs, metadata), output JSON schema (mapped to feedback keys, scores and comments), model, provider credential | Python worker, thin OpenAI-compatible adapter: one chat completion with `response_format` JSON schema where supported; the result is validated against the schema; an invalid result is an evaluator error (no repair loop, to keep token use small) |
| Code (Python) | Source defining `evaluate(run, example) -> dict`, timeout | Python worker, in a separate `python -I` subprocess with an empty environment (no credentials), a temporary working directory, CPU and wall-clock limits, JSON over stdin/stdout |
| Decision (later) | Typed questions (System One API) | `DecisionProvider` ([section 16.2](#162-decision-models)) |

- **Rules** attach evaluators to a project (online, with filter and sampling
  rate; the filter can select any run, root or child, and defaults to root
  runs) or to a dataset (offline: applied to runs of every experiment on that
  dataset). A rule can be backfilled over a past time range at backfill
  priority.
- **Decided** ([ADR 0016](adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md)):
  evaluators are versioned (jobs name the revision they evaluate with),
  prompts use `{{ path }}` variables, the judge's output schema maps
  each property to a feedback key, evaluator errors are error feedback
  and failed jobs, rules scan with a fresh and a settle cursor, one
  scheduler leads under an advisory lock while a per-page
  compare-and-set keeps concurrent ones correct, and backfills are
  chunked, resumable and held back by the queue's depth.
- **Evaluator executions are traced:** each execution is a run tree (an
  evaluator chain run with the LLM call as a child, carrying token usage) in
  the workspace's `evaluators` project, the same project the SDK's
  `evaluate()` uses ([data model 11](contracts/data-model.md#11-datasets-examples-and-experiments)).
  The resulting feedback points at it with
  `source_run_id`, so the UI links from a score to the judge's reasoning and
  cost.
- **As built** (`python/worker`: `orrery_worker.kinds.evaluate_run`,
  `orrery_worker.evaluators`): templates follow
  `docs/contracts/evaluator-templates.json`, which orrery-core and the
  worker both test against; the judge asks for `response_format`
  `json_schema` (strict, properties in the evaluator's order) and, when
  the provider refuses it (422 naming its status), once more in JSON
  mode with the schema in a last system message; a single surrounding
  Markdown fence is stripped before parsing. A code evaluator runs in
  `python -I` with an empty environment and a fresh temporary
  directory, its limits lowered by the child itself before the source
  runs (soft and hard: CPU seconds, address space, 16 MiB files, 64 open
  files, no core dumps and, on Linux, at most 128 processes and threads
  beyond those its user already has, so a fork bomb stops there (root is
  exempt; red-team RT-07); inside the empty network namespace below, exactly
  128, however many of its user's other processes end meanwhile), then,
  on Linux with Landlock (5.13 and later), put
  in a Landlock domain of its own, so the kernel refuses it the
  environments, memory and descriptors of every process outside it (the
  worker's token and orrery's keys in `/proc/<pid>/environ` among them;
  red-team RT-06). Where the kernel offers Landlock ABI 4 (Linux 6.7) on
  x86-64 or arm64, the domain also refuses every TCP `connect` and `bind`,
  and a seccomp filter refuses what those rules leave open: sockets other
  than TCP, UDP and netlink (MPTCP, SCTP, SMC, Unix sockets; only connected
  Unix stream and seqpacket socket pairs stay, with protocol 0 or `PF_UNIX`
  and normal close-on-exec/nonblocking flags), TCP Fast Open (`MSG_FASTOPEN`),
  `listen` and io_uring, and,
  where the host lets an unprivileged process make a user namespace (the
  worker probes it as it starts and logs whether UDP is closed), the child
  first enters an empty network namespace, which closes UDP, and drops the
  capabilities it gave; a child
  that cannot enter all of it runs no source
  ([ADR 0043](adr/0043-network-isolation-for-code-evaluators.md)). Elsewhere
  the worker refuses code evaluators, as error feedback naming the missing
  kernel feature, unless `ORRERY_WORKER_ALLOW_WEAK_CODE_SANDBOX=true`
  accepts the weaker sandbox; it says which as it starts, and each evaluator
  run carries `extra.metadata.orrery_code_sandbox` (`network-isolated`,
  `weak` or `refused`). Its session is killed after the wall-clock limit
  plus 2 s, its result at most 1 MiB of JSON on stdout (its prints go to
  stderr). The address-space limit is enforced on Linux (a test runs
  there); macOS accepts it without enforcing it. The dry run (`POST /api/v1/evaluators/test`) runs a
  stored evaluator or an unsaved definition (carried in the job as JSON
  text, which `jsonb` would reorder) on one run through the queue at
  interactive priority and returns the job with the feedback it would
  have written, evaluator errors included; it writes none.
- **The v1 code sandbox is not a security boundary.** It prevents accidents
  (credential leakage through the environment, its own or another
  process's, runaway loops, TCP connections), not attacks. With the network
  isolation (Linux 7.0, arm64), an evaluator's TCP `connect` to orrery's
  listeners, its stores, an outside address and the instance metadata
  address 169.254.169.254 fails with `EACCES` before a packet leaves, as
  do `bind`, `listen`, MPTCP, TCP Fast Open and Unix sockets (Docker's
  among them); tests in `python/worker` and `python/e2e` and every red-team
  round (`scripts/security.sh redteam`) probe it. In its empty network
  namespace (Linux 7.0 with `kernel.apparmor_restrict_unprivileged_userns=1`
  allows it to an unconfined worker) a UDP datagram to any address fails
  with `ENETUNREACH`, as red-team rounds probe; where the host refuses the
  namespace, it can send UDP to any address and receive it on a port it
  binds. What an evaluator can
  still do, as those rounds measure: use connected Unix stream/seqpacket
  pairs and netlink (inside
  the empty namespace, only that namespace's), read and write files
  its user may (outside its working directory too), signal the worker,
  orrery and the other processes of its user, and start a process in a
  session of its own that outlives the job (bounded only by the CPU limit
  it inherits). Its limits cannot be raised, and the
  environments, memory and ptrace of processes outside its Landlock domain
  are refused. With `ORRERY_WORKER_ALLOW_WEAK_CODE_SANDBOX` on a kernel
  without the isolation, TCP and Unix sockets stay open as well.
  This is acceptable while orrery is private and code evaluators are written by
  workspace members. Before code evaluators are offered to untrusted tenants,
  they need real isolation: Pyodide or Deno isolates locally, Lambda tenant
  isolation or Firecracker in AWS, as the research report recommends.
  **Open question:** signals, the file system and, where the host refuses
  unprivileged user namespaces, UDP for the v1 subprocess (Landlock's
  signal scope from ABI 6 and filesystem rules are candidates) and the
  timeline for the stronger sandbox.

Evaluator retries keep attempt errors on separate child runs. The logical
root's `outputs.outcome` records the latest evaluator outcome together with
its results; its trace status records orchestration completion. This avoids
leaving a successful retry with an un-clearable error from an earlier
attempt (ADR 0016).

## 11. API surface

### 11.1 orrery API

- Mounted at `/api/v1`, JSON, cursor pagination, workspace-scoped.
- Resources: workspaces, projects, runs (query with the filter AST, search,
  run detail, field fetch), traces, replays (edited steps an agent is run
  again from), threads, project stats, feedback, datasets,
  examples (including "create from runs"), experiments and comparison,
  evaluators, rules, annotation queues and review, API keys, provider
  credentials.
- Every HTTP response of the process, on every surface and error path, is
  sent with `X-Content-Type-Options: nosniff`,
  `Cross-Origin-Resource-Policy: same-origin`,
  `Cross-Origin-Opener-Policy: same-origin` and
  `Cross-Origin-Embedder-Policy: require-corp`. They bound what a browser does
  with an answer and do not enable CORS. A handler may set a stricter value of
  its own, as attachment downloads do.
- The worker API lives under `/api/v1/worker`: lease, heartbeat, complete
  and fail with a worker token, and the LLM proxy
  (`/worker/llm/chat/completions`) with a job key. Jobs are listed, read,
  retried and cancelled by users under `/api/v1/jobs`.
- The OpenAPI document [`api/openapi.yaml`](../api/openapi.yaml) is written
  first and checked in ([ADR 0010](adr/0010-checked-in-contracts.md));
  `just lint` validates it. The Rust handlers implement it (`orrery-api`'s
  `v1` module, served by the `all` and `api` roles), and two tests keep them
  together: every operation of the document is routed exactly once from
  one table (every currently specified operation is implemented), and an
  integration test drives every operation
  against real stores and validates each response's status and body
  against the document, with every object schema made strict so an
  undeclared field fails. The UI's TypeScript types are generated from it
  with `openapi-typescript` (`ui/src/api/schema.gen.ts`), and `just lint`
  fails when they are stale.
- Requests are read in the API's error shape: JSON bodies must be declared
  JSON (415 otherwise, which also makes a cross-site browser request
  preflighted, so a web page cannot drive a local-mode orrery with a
  form) and are at most 1 MiB (413); errors name the invalid field,
  never the submitted value.

### 11.2 LangSmith-compatible API

Mounted at `/langsmith`, so the SDK is configured with
`LANGSMITH_ENDPOINT=http://127.0.0.1:8484/langsmith`. Paths and JSON shapes
mirror LangSmith; nothing orrery-specific is added under this prefix except
the download route of attachment URLs. Handlers
are thin adapters onto the same services the orrery API uses.

| Group | Endpoints (summary; the contract has the full list and priorities) |
| --- | --- |
| Info | `GET /info` returning `version`, `batch_ingest_config` and `instance_flags` (with the flags the pinned SDK reads, such as zstd support) |
| Runs | `POST /runs`, `PATCH /runs/{run_id}`, `POST /runs/batch`, `POST /runs/multipart`, `GET /runs/{run_id}`, `POST /runs/query` |
| Projects (sessions) | `POST /sessions`, `GET /sessions`, `GET /sessions/{id}`, `PATCH /sessions/{id}`, `DELETE /sessions/{id}` |
| Feedback | `POST /feedback`, `GET /feedback`, `GET /feedback/{id}`, `PATCH /feedback/{id}`, `DELETE /feedback/{id}`, plus `feedback.*` multipart parts |
| Datasets and examples | `POST/GET/DELETE /datasets`, dataset versions and tags, the multipart `/v1/platform/datasets/{id}/examples` endpoints, the legacy JSON `POST /examples`, `POST /examples/bulk`, `PATCH /examples/{id}`, `PATCH /examples/bulk`, `GET /examples`, `GET/DELETE /examples/{id}`, attachment downloads |
| Feedback configs | `GET/POST/PATCH/DELETE /feedback-configs`, enforced by both feedback APIs |
| Annotation queues | Queue CRUD, add runs by ids or full lookup keys, list/read/remove memberships and pending size; native `/api/v1` reserves and submits reviews |
| Experiments (`evaluate()`) | Sessions with `reference_dataset_id`, runs with `reference_example_id`, feedback, the final session PATCH |
| OTel | `POST /otel/v1/traces` |

P2 (501 until implemented): `POST /runs/stats`, prompt hub, sharing and
the v2 (SmithDB) resources, among others.

The endpoint-by-endpoint contract, with priorities, is
[docs/contracts/langsmith-compat.md](contracts/langsmith-compat.md); the
end-to-end tests against the pinned SDK versions remain the final arbiter
([ADR 0005](adr/0005-langsmith-sdk-compatibility-and-otlp-ingest.md)). The
`/v1/platform/datasets/{id}/examples` multipart endpoints are required (the JS
SDK creates examples only through them), and v1 supports a defined subset of
LangSmith's run filter DSL (`and(eq(run_type, "llm"), gt(latency, 2))`) in
`POST /runs/query`, parsed into the same filter AST the orrery API and rules
use.

### 11.3 OTLP

`POST /v1/traces` and `POST /langsmith/otel/v1/traces` (protobuf and JSON,
gzip or zstd) and gRPC `opentelemetry.proto.collector.trace.v1.TraceService/Export`
(implemented in `orrery-api`'s `otlp` module: tonic serves HTTP/2 and the
gRPC trailers, the unary call is handled without a generated server so
ingest gets the message as received; [section 5.2](#52-otlp-ingest)).
Metrics and logs are not accepted in v1 (`/v1/metrics` and `/v1/logs` are
not served).

## 12. UI architecture

[docs/ui.md](ui.md) is the UI's plan and the record of what is built: its design rules,
screens, states, and where it differs from this section (its section 11).

- **Stack:** React 19 + TypeScript + Vite SPA, TanStack Router and Query,
  TanStack Table and Virtual, Tailwind CSS v4; API types generated from the
  OpenAPI document. No Next.js and no Node server: the built assets are served
  by the Rust binary (embedded in release builds) at `/`, with an SPA fallback
  for client routes ([docs/ui.md](ui.md) section 5). The fonts, Inter and
  JetBrains Mono, are self-hosted among those assets
  ([ADR 0032](adr/0032-inter-and-jetbrains-mono-under-the-ofl.md)).
- **Development:** the Vite dev server (`just ui-dev`) proxies `/api` and
  `/langsmith` to `orrery --role all` on `127.0.0.1:8484` (`just run`). It forwards
  its own pages' Origin as orrery's, so local admission passes without
  `ORRERY_HTTP_ALLOWED_ORIGINS`, and passes any other Origin unchanged
  (`ui/src/dev-proxy.ts`, [docs/ui.md](ui.md) section 5).
- **Routes:** workspace-scoped pages for projects, runs table, trace view,
  threads, stats, datasets, experiments and comparison, annotation queue
  review, and settings (API keys, provider credentials, evaluators, rules).
- **State:** filters, time range and selection live in typed URL search params,
  so every view is a shareable link. Server state lives in TanStack Query with
  cursor pagination.
- **Trace view:** the API returns a payload-free skeleton. The tree is built in
  a Web Worker for large traces; tree rows are virtualized, and each waterfall
  bar sits in its row, which stays smooth on a synthetic 50,000-run trace
  ([docs/ui.md](ui.md) section 11). Payloads load per run on demand; large JSON is parsed off the
  main thread and shown as a lazily expanded viewer.
- **Live data:** polling for open traces in v1; server-sent events later
  ([section 16.1](#161-ai-workers-and-multi-agent-traces)).
- **Tests:** vitest with Testing Library for screens and rules, and a browser
  end-to-end test (`just ui-e2e`) that drives headless Chromium through
  playwright-core against the release binary ([docs/ui.md](ui.md) section 5).

**Open question:** whether large tables and aggregates should move from JSON to
Arrow IPC (the research report's recommendation for big result sets) once
JSON becomes the bottleneck.

## 13. Testing strategy

Details and rationale are in [ADR 0008](adr/0008-testing-with-real-containers-and-openrouter.md).

| Layer | What | Runs in |
| --- | --- | --- |
| Rust unit | Parsers (LangSmith JSON and multipart, OTLP protobuf and JSON), normalization rules, merge semantics (including property tests that permute event order), filter AST, crypto envelope, queue state machine | `just test`, CI `check` |
| Rust integration | Real ClickHouse and Postgres from `deploy/docker-compose.yml`: storage conformance suite for the `Storage` trait, schema migrations, merge-on-read queries, lease fairness and rate limits under concurrency, tenant isolation, archive replay rebuilding identical runs and feedback from requests of both protocols and feedback changes of both APIs (built; project tombstones join the test with that feature) | `just test-integration` (`scripts/test-integration.sh`; tests marked `#[ignore = "needs containers: just test-integration"]`), CI `integration` |
| Python unit | The worker's settings, API client, LLM adapter, lease loop (against a fake orrery on `httpx.MockTransport`: completion, failures, lost leases, shutdown, backoff, logs without secrets) and registry; schema validation and the code-evaluator subprocess with their job kinds | `just test` |
| UI | vitest component tests of whole screens against a fetch typed by the contract | `just test` |
| UI end-to-end | The release binary serving its embedded UI, in local mode and with API keys, on a compose project of its own; runs sent through the real `langsmith` SDK; headless Chromium driving sign-in, workspace and project switch, the traces list, search, filters, a refused filter, sort, paging, theme and phone width, the Projects and Threads screens by keyboard at 360 px in both themes, workspace settings (rename, a new workspace, a key shown once, revoking the key in use, a provider credential added, tested against a provider local to the test, rotated and deleted with its key never back in the page, feedback keys, model prices with a pattern the server refuses, and a queued job listed, filtered, cancelled and retried on its page; keyboard only and phone width), every admin screen at desktop and phone width in both themes with its empty state, a job in each state through a worker token, and the served headers, caching and fonts. No model call | `just ui-e2e` (`scripts/ui-e2e.sh`), not in CI yet |
| End-to-end | A freshly built `orrery --role all` supervising the real `orrery-worker`, and a second process with API keys on the same stores; the real `langsmith` SDK (`@traceable`, wrapped OpenAI-compatible client, multipart + zstd, `evaluate()` and `aevaluate()` with a client-side LLM judge; with an orrery-side judge), native runner experiments, authenticated attachment evaluation and annotation reviews through both SDKs; and the real OpenTelemetry SDK (OTLP HTTP and gRPC, GenAI instrumentation); a provider credential stored through the API whose connection test runs as a job leased by the worker, through the LLM proxy, with its usage recorded and its token bucket corrected; real LLM calls through the shared provider chain | `just e2e`, CI `e2e` |

- LLM tests must use the ordered OpenAI → Anthropic → OpenRouter provider
  chain in [ADR 0008](adr/0008-testing-with-real-containers-and-openrouter.md).
  Only exhausted quota/credits/billing permits fallback; transient 429/5xx
  retry on the same provider. Provider and model can be pinned with
  `ORRERY_TEST_LLM_PROVIDER` / `ORRERY_TEST_MODEL`. Prompts and output limits
  stay tiny; secrets stay out of diagnostics and reports.
- Integration tests isolate themselves with fresh workspace ids (and fresh
  ClickHouse databases where schema changes are tested), so they can run in
  parallel against one container set. Crates above the metadata store get a
  fresh, migrated Postgres database from `orrery_meta::testing` (feature
  `testing`), so they never issue Postgres SQL themselves.
- The blob store is tested on temporary directories and in memory, and its
  S3 backend against SeaweedFS (Apache-2.0; MinIO is AGPL) from
  `deploy/docker-compose.yml`: `scripts/test-integration.sh` (`just
  test-integration`, CI) starts it with the databases and sets
  `ORRERY_TEST_S3_URL` and the `AWS_*` variables (never inherited from
  the shell). Without them the S3 test fails saying why, instead of
  passing without running.
- Clippy denies `unwrap`, `expect`, `panic!`, `todo!`, `unimplemented!`,
  `unreachable!` and unchecked indexing or slicing in production code
  (workspace lints in `Cargo.toml`), so untrusted input cannot panic a
  process; tests, benchmarks and the `testing` support modules may.
- `just lint` also checks the license of every Rust, Python and UI dependency
  against the policy of [ADR 0009](adr/0009-dependency-license-policy-and-private-first-repo.md)
  and the exceptions of [ADR 0011](adr/0011-license-exceptions-and-automated-license-checks.md).
  [ADR 0020](adr/0020-test-only-license-and-fixture-exceptions.md) authorizes
  test-only numpy/Pillow exceptions and licensed test-data use; the shipped
  dependency allowlist is unchanged.
  [ADR 0032](adr/0032-inter-and-jetbrains-mono-under-the-ofl.md) allows the UI's two
  fonts, Inter and JetBrains Mono, under the SIL Open Font License, and no other
  package under it.

## 14. Deployment: local now, AWS later

| Concern | Local (v1) | AWS (later) |
| --- | --- | --- |
| orrery | `just run`: `orrery --role all` on `127.0.0.1:8484` | Same image; separate Deployments per role (`api`, `ingest`, `worker`) on EKS, Graviton (arm64) nodes, autoscaled |
| Eval workers | `orrery-worker` process | Python worker Deployment autoscaled on queue depth |
| ClickHouse | `clickhouse/clickhouse-server:26.8` in docker compose on `127.0.0.1:18123` | ClickHouse Cloud or self-managed ClickHouse |
| Postgres | `postgres:18-alpine` in docker compose on `127.0.0.1:15432` | RDS / Aurora PostgreSQL |
| Blob store | Local filesystem under `./.orrery/` (gitignored) | S3 (payloads, attachments, archive) with lifecycle rules, including one that aborts incomplete multipart uploads (a crash mid-upload leaves one behind) |
| Secrets | `ORRERY_MASTER_KEY` from the environment | KMS-wrapped DEKs; bootstrap secrets from a secrets manager; workload identity for S3 and KMS |
| Traffic | Direct | Load balancer routing by path prefix; gRPC on its own listener |
| Tenancy | One organization and workspace by default | Pool model: shared clusters, `workspace_id` everywhere; silo or BYOC for regulated customers later |

**Rolling upgrades** ([ADR 0038](adr/0038-migrate-then-roll-and-versioned-page-cursors.md)).
The runbook for moving a deployment from N-1 to N:

1. Run N's `orrery migrate` once. N-1 processes keep working on schema N: every
   migration keeps the previous release's processes working (drill U-05).
2. Replace the `ingest` and `worker` processes in any order; N-1 ones may run
   beside N ones until the roll ends. Roll the `worker`s promptly: an N-1 worker
   leading the rule scheduler does not advance a backfill whose stored cursor N
   moved to a newer version.
3. Replace the `api` processes together, or drain each behind the load balancer
   before it stops, so one client's page walk is not served by both versions. A
   page cursor is versioned and never portable to an older API: one a newer
   process issued answers 400 `cursor_version_unsupported` (`details.field`
   `cursor`), and the client restarts from the first page.
4. Never start N-1 against schema N to roll back: it refuses (drill U-06).
   Rolling back is a restore of the stores.

Trace deletion and redaction ([ADR 0034](adr/0034-personal-data-redaction-and-erasure.md))
reuse a fence and tombstones and remove physical data in a background pass;
retention stays a separate decision and must reuse this path.

**Open question:** per-workspace retention (it must reuse the deletion path and
keep tombstones, ADR 0034; ClickHouse TTL cannot vary per tenant directly; options are retention-class partitions or lightweight deletes,
plus blob lifecycle rules).

## 15. Self-observability

- **Logs:** `tracing` with `tracing-subscriber` on stderr; human-readable
  locally (without colour codes when stderr is not a terminal), JSON in
  deployments (`ORRERY_LOG_FORMAT=json`). Every HTTP request gets a request
  id: the client's `x-request-id` when it is 1 to 128 characters of letters,
  digits and `-_.:/+=` (anything else could forge or bloat log lines), else
  a fresh UUID v7. It is echoed in the response's `x-request-id` (errors and
  unknown paths included) and carried by the `http_request` span, so every
  log line of the request has it; OTLP/gRPC calls get the same in a
  `grpc_request` span and response metadata. An ingest request's own id
  (the archive's `request_id`, from which event ids derive) is a separate
  server-generated UUID, logged as `ingest_request_id`: a client-chosen
  value never feeds event ids.
- **Redaction:** `x-api-key`, `Authorization`, the worker token, provider
  secrets and the master key are never logged; a redaction layer for headers
  and credential types is covered by tests.
- **Metrics:** `GET /metrics` in the OpenMetrics text format (which
  Prometheus scrapes), from `prometheus-client` (Apache-2.0 OR MIT, the
  Prometheus project's own Rust client: typed families, no global macros,
  no protobuf). One registry per process (`orrery_core::metrics`), so every
  process reports only its own work and a deployment scrapes every pod.
  Every role serves it, unauthenticated (it holds no tenant data), on the
  HTTP listener, or on `ORRERY_METRICS_LISTEN` when set, which keeps it off
  a public load balancer (the recommended setting outside local mode). In that
  case the main listener returns 404 for `/metrics`. The
  series, all prefixed `orrery_`:
  - HTTP: `http_requests_total{method, route, status}`,
    `http_request_duration_seconds{method, route}`,
    `http_requests_in_flight` (`route` is the route template, never a path);
  - `ingest_unresolved_project_total`: deferred updates committed to the
    default project after failed resolution, including shutdown fallback.
    This is a process-local cumulative counter, exported by `/metrics`.
  - ingest: `ingest_requests_total{protocol, result}` (`ok` or the error
    kind), `ingest_body_bytes_total{protocol}`,
    `ingest_operations_total{protocol, result}` (accepted, rejected,
    duplicate, deferred), `ingest_rejected_operations_total{reason}`,
    `ingest_feedback_total`, `ingest_deferred_updates`,
    `ingest_priced_events_total` (run events whose cost ingest computed
    from model prices), `ingest_ignored_empty_extras_total` (patches whose
    empty `extra` provided nothing), `ingest_unmapped_usage_spans_total`
    (live OTLP spans that report a token count and reach the last run-type
    rule, `chain`; a prompt to look for a missing producer profile, not a
    count of lost tokens, since correct wrappers count too);
  - memory budgets: `memory_budget_bytes{budget}`,
    `memory_budget_reserved_bytes{budget}`,
    `memory_budget_rejections_total{budget}` (`ingest`, `read`);
  - trace store: `store_queries_total{operation, outcome}` and
    `store_query_duration_seconds{operation}` per `Storage` read (and
    per example write of the metadata store, operation `examples_write`,
    outcome `ok`, `rejected` or the failure);
    `writer_groups_total{outcome}`, `writer_group_rows`,
    `writer_group_bytes`, `writer_group_writes`,
    `writer_group_duration_seconds`, `writer_insert_retries_total`,
    `writer_buffered_bytes` for the group commit;
  - archive and blob store: `archive_segments_total{outcome}`,
    `archive_group_records`, `archive_segment_bytes`,
    `archive_segment_duration_seconds`, `archive_buffered_bytes`, `archive_scrub_failed_total`, `archive_scrubbed_total`,
    `blob_operations_total{operation, outcome}`,
    `blob_operation_duration_seconds{operation}`,
    `blob_orphans_deleted_total{kind}` (`run_attachment`, `example`: blobs
    of crashed writes the `worker` role's sweep deleted);
  - Postgres: `postgres_pool_connections{state}` (idle, busy),
    `postgres_pool_max_connections`;
  - job queue: `queue_lease_duration_seconds` (one lease transaction),
    `queue_leased_jobs_total{kind}`, `queue_empty_leases_total` (lease
    requests that returned nothing after waiting),
    `queue_rate_limited_total` (jobs deferred and calls refused by a
    bucket), `queue_job_outcomes_total{kind, outcome}` (`succeeded`,
    `failed`, `retried`, `expired`, `requeued` (a lease that ended because
    orrery could not answer; ADR 0039), `cancelled`) and
    `queue_jobs{kind, status}` (queued and leased jobs, sampled every
    15 s by the `worker` and `all` roles; no series in the others); `kind` is a kind
    this version knows, else `other`; `queue_compaction_backlog` (terminal jobs
    past the retention horizon left after this process's last compactor run,
    failed and held runs included, counted up to one million; 0 in a process
    that does not run it, so take the maximum across processes),
    `queue_jobs_compacted_total`, `queue_compaction_runs_total{outcome}`
    (`ok`: nothing eligible left before the run's cutoff; `partial`: the
    budget ran out or the rows left were locked; `error`; `held`: compaction
    disabled) and `queue_compaction_last_success_timestamp_seconds` (Unix
    time of this process's last `ok` run; its age, with `error` runs, carries
    the alert when Postgres is down);
  - outbound LLM calls: `llm_calls_total{caller, outcome}` (`caller`
    `proxy`, `credential_test` or `chat`; `outcome` `ok`,
    `provider_rate_limited`, `provider_error`, `provider_rejected`,
    `redirected`, `rate_limited`, `credential_unusable`, or the client's
    error: `egress_denied`, `connect_failed`, `timeout`, `too_large`,
    `protocol_error`, `bad_header`) and
    `llm_call_duration_seconds{caller}` (calls the provider answered);
  - rule scheduler ([section 5.4](#54-online-evaluator-job)):
    `rule_scheduler_leader` (1 in the process that leads),
    `rule_ticks_total{outcome}` (`ok`, `error`),
    `rule_tick_duration_seconds`,
    `rule_runs_scanned_total{pass}` and `rule_jobs_enqueued_total{pass}`
    (`fresh`, `settle`, `backfill`), and `rule_watermark_lag_seconds`
    (the largest fresh-cursor lag in the visited rules' pre-tick snapshot;
    includes grace and scan backlog, and is not a global queue-latency SLO);
  - experiment runner: `experiment_runner_ticks_total{outcome}` (`ok`,
    `error`) and `experiment_runner_tick_duration_seconds`; ticks visit
    at most 100 runners, skipping row locks held by other processes;
  - `build_info{version, role}`.

  A family without labels is listed from the first scrape (at 0); one
  with labels appears with its first series, so a scrape of a process
  that has, say, made no LLM call yet does not list `llm_calls_total`
  (absent means 0). A unit test checks that this list names every
  family the registry holds.

  No label takes a tenant, project, run or trace id, or any other value
  without a bound set by the code: one tenant could otherwise create series
  without limit. Per-workspace views belong in orrery's own API, not in
  metrics.
- **Traces (planned):** orrery's own spans can be exported over OTLP to an external
  endpoint (off by default). orrery never sends its own traces into the same
  instance by default, to avoid feedback loops.
- **Health:** `/healthz` (liveness: answers `ok` without touching a
  dependency) and `/readyz` (readiness: checks the trace store, Postgres and
  the blob store concurrently, two seconds each, and answers 200 or 503 with
  `{"status", "checks": {"trace_store", "postgres", "blob_store"}}`, each
  `ok` or `unavailable`, never an error message). The roles that acknowledge
  writes (`all`, `ingest`) add `blob_store_writable`: a probe write of
  `health/write-probe`, whose result stands for three seconds, so readiness
  never writes per request and a blob root that stops taking writes (a
  read-only file system, a revoked bucket policy) makes the process unready
  within that time; `api` and `worker` only read the store, as before.
- **Evaluator cost visibility:** because evaluator executions are traced, the
  cost of evaluation shows up in orrery itself.

## 16. Extension hooks

### 16.1 AI workers and multi-agent traces

- **Heartbeats:** the `heartbeat` event kind exists in the schema from day one.
  A heartbeat carries the run identity and optionally a partial snapshot
  (outputs so far, token usage so far). A future orrery SDK `SpanProcessor`
  emits `start` on span start and periodic heartbeats for long spans.
- **Zombie detection:** derived at read time, no writes needed: a run that has
  sent at least one heartbeat, has no `end_time`, and whose last heartbeat was
  received longer ago than the project's heartbeat TTL has status `zombie`
  (server receive time, so producer clock skew does not matter). Runs that never
  heartbeat stay `pending`, so ordinary long runs are not flagged. The `worker`
  role can later emit notifications for new zombies. `root_state` is a
  trace-level delivery fact, not a run status: a run that never heartbeats
  stays `pending`, whatever its trace's `root_state`.
- **Cross-process traces:** storage is keyed by `trace_id`, and ingest never
  assumes that a trace arrives in one request or from one process. Children may
  arrive before parents; the trace view shows them under a placeholder until
  the parent arrives. W3C `traceparent`/`baggage` and LangSmith
  `langsmith-trace`/`baggage` propagation happen in the SDKs; the server only
  needs this property.
- **Span links:** OTLP span links are stored on the run (linked trace id, run
  id and attributes) now, for fan-in/fan-out views later.
- **Live views:** `last_received_at` and the `runs_changed` view support
  incremental "what changed since" queries; server-sent events stream these deltas later. Trace skeletons
  without payloads keep very large traces loadable; server-side subtree paging
  can be added behind the same endpoint.

### 16.2 Decision models

- The Python worker defines `LLMProvider` (chat, structured output, usage) and
  will gain a sibling `DecisionProvider` speaking the System One API: a state
  plus typed questions (`noul`, `choice`, `score`) in, calibrated probability
  distributions out. Providers are BYOK like LLM providers.
- The evaluator kind `decision` is reserved. Feedback can already store a full
  probability distribution (in `value` and `extra`), so calibration (ECE,
  reliability curves) can be computed later from feedback joined with human
  labels from annotation queues.
- **How a decision evaluator plugs in**
  ([ADR 0016](adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md)):
  a `DecisionConfig` variant of `orrery_core::evaluator::EvaluatorConfig`
  (its questions and the decision model, `feedback_keys` from the
  questions), a migration allowing the kind in `evaluators` and
  `evaluator_revisions`, a `DecisionProvider` grant and proxy beside the
  LLM one if the provider is called through orrery, and a branch of the
  worker's `evaluate_run` dispatch by kind that writes each question's
  distribution as feedback (`value` and `extra`). Revisions, rules, the
  scheduler, job payloads (which name the revision), the evaluator run
  tree, deterministic feedback ids and error feedback stay as they are.
- OpenInference's `DECISION` span kind maps to `run_type = "decision"`;
  `run_type` is an open string, so no schema change is needed.

### 16.3 A custom storage engine behind the Storage trait

- `orrery-storage` exposes a `Storage` trait (implemented): grouped durable
  writes of events, feedback rows and attachments with backpressure, run
  detail (one run, or up to 1,000 by trace and id) and stored identities,
  runs queries with the filter AST, full-text search, sort and cursors,
  changed runs since a receive watermark, trace trees (one, or up to
  1,000 sharing the 50,000-run cap), threads, project stats and
  bucket-free totals, the latest run start of projects, and feedback
  writes, reads, lists and stats. Every call takes a `WorkspaceScope` and every query is bounded (by
  time, ids or a watermark). ClickHouse is the first implementation; no
  ClickHouse SQL exists outside this crate, and no ClickHouse type appears
  in the trait.
- A conformance test suite defines the trait's behavior (merge semantics,
  filters, pagination, search) and runs against every implementation. The
  ClickHouse tests compare every read with the reference merge of
  `orrery-core` (`MergedRun::merge`) and every filter with a plain-Rust
  evaluation, so another engine can reuse them.
- Migration path to a Rust + S3 engine (DataFusion, Parquet, later Vortex):
  replay the raw archive into the new engine, dual-write new events, compare
  query results with shadow reads, then cut over per workspace. Payloads
  already live outside the engine and stay where they are.

## 17. Open questions

Collected from the sections above:

1. Resolved: `--role all` supervises a local `orrery-worker` subprocess
   when `ORRERY_WORKER_COMMAND` is set
   ([ADR 0015](adr/0015-local-mode-supervises-the-python-worker.md)).
2. Resolved: commands are subcommands next to the global server flags
   (`orrery migrate`, `orrery admin create-organization|create-workspace|create-api-key`,
   which print JSON on stdout; [section 4](#configuration)).
3. Resolved: orrery's own experiment runner starts with an
   OpenAI-compatible chat target executed through the LLM proxy
   ([section 5.5](#55-offline-experiment)).
4. Resolved: the OTel-to-run id mapping follows the LangSmith SDK's hybrid
   mode ([section 6.1](#61-identifiers)).
5. Per-key merging of `metadata` and `tags`
   ([section 6.2](#62-run-events-and-merge-semantics)). Updates for runs not
   seen yet and producer clock skew are resolved there.
6. Resolved: default model prices come from a reviewed seed migration and
   `orrery admin sync-prices`, which imports OpenRouter's public models API
   ([section 6.3](#63-derived-fields)).
7. Final ClickHouse sort keys, a settled-runs table and rollups
   ([section 6.4](#64-clickhouse-layout)).
8. Content-addressed payload storage ([section 6.5](#65-payload-offload)).
9. Archive segment layout for multi-tenant S3
   ([section 6.6](#66-raw-event-archive-and-replay)).
10. UI authentication outside local mode ([section 7](#7-tenancy-and-auth)).
11. Resolved: an orrery-side LLM proxy keeps keys in Rust
    ([ADR 0013](adr/0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md)).
12. The stronger code sandbox; its TCP and Unix sockets are closed, and
    UDP where the host allows an empty network namespace
    ([ADR 0043](adr/0043-network-isolation-for-code-evaluators.md)); signals,
    files and UDP elsewhere remain ([section 10](#10-evaluators)).
13. Resolved: newer LangSmith SDK paths and the run filter DSL subset are
    specified in [langsmith-compat.md](contracts/langsmith-compat.md)
    ([section 11.2](#112-langsmith-compatible-api)).
14. JSON versus Arrow IPC for large UI result sets
    ([section 12](#12-ui-architecture)).
15. Per-workspace retention ([section 14](#14-deployment-local-now-aws-later)).
16. Resolved: metrics use `prometheus-client`, served at `/metrics`
    ([section 15](#15-self-observability)).
17. Resolved for v1: priority classes stay strict within a workspace,
    and the starvation is measured
    ([section 9](#9-job-queue-rate-limiting-and-fairness)).
18. The repository license if orrery is open-sourced ([ADR 0009](adr/0009-dependency-license-policy-and-private-first-repo.md)).

## 18. Deviations from the research report

| Research report recommends | v1 does | Why |
| --- | --- | --- |
| Custom Rust LSM trace engine on S3 (DataFusion + Parquet, later Vortex) | ClickHouse with an event model behind the `Storage` trait, plus a raw archive for replay | Reach LangSmith parity first; the report itself names this as the fallback for teams with fewer than four storage engineers ([ADR 0003](adr/0003-clickhouse-with-an-event-model.md)) |
| SQLite metastore and queue in local mode | Postgres in docker compose | One database dialect to build and test; SQLite local mode is deferred |
| Built-in judges in Rust workers, Python only for ecosystem evaluators | All evaluators in Python workers | One evaluator runtime in v1; Rust keeps queue semantics ([ADR 0002](adr/0002-rust-data-plane-python-eval-workers-react-ui.md)) |
| any-llm for the Python provider layer | An in-house thin OpenAI-compatible adapter over plain HTTP | Smallest possible dependency surface after the 2026 LiteLLM compromises ([ADR 0007](adr/0007-byok-and-a-thin-openai-compatible-llm-adapter.md)) |
| Pyodide/Deno locally and Lambda tenant isolation in AWS for code evaluators | A minimal subprocess sandbox, without TCP or Unix sockets on Linux 6.7 and later, and without UDP where the host allows an empty network namespace ([ADR 0043](adr/0043-network-isolation-for-code-evaluators.md)) | Private v1 with trusted authors; stronger isolation before untrusted tenants ([section 10](#10-evaluators)) |
| Tantivy per segment, later a custom index | ClickHouse text index on preview columns | Comes with the chosen engine |
| Arrow IPC for large UI payloads, SSE for live traces | JSON and polling | Simpler first; both remain open |
| `IngestLog` with a local WAL, S3 segment flush, optional Kafka | Group commit to ClickHouse plus an append-only archive in the blob store | Same durability idea without a separate log in v1 |

## 19. Architecture decision records

Decisions are recorded as ADRs under `docs/adr/`; the
[ADR index](adr/README.md) lists them with their status.

### Annotation submission acceptance (campaign D8)

An annotation item accepts one completed or skipped submission; subsequent
submissions return 409 without changing feedback or examples. Required rubric
answers and copy inputs are validated before feedback writes. Dataset copying
requires explicit opt-in; the queue default only selects a destination after
opt-in. The example revision and item state commit together, while deterministic
feedback IDs permit retry after interrupted external archive/trace-store writes.
See [ADR 0018](adr/0018-annotation-queue-reservations-and-reviews.md) for lock order
and recovery semantics. Queue deletion preserves accepted feedback.

### Portable quantile aggregation

Project and experiment quantiles adopt the bounded bottom-8,192 SHA-256
full-identity sample and R7 interpolation in [data-model §13](contracts/data-model.md#13-portable-quantile-sampling-v1).
[ADR 0027](adr/0027-portable-quantile-sampling.md) records the compatibility
boundary and rollout verification requirements. This changes read-time
aggregates, not stored events or replay mappings.

### Search token compatibility

Full-text indexes and unindexed predicates use the portable scalar classes and
Turkish-I-aware folding in [data-model §4.3](contracts/data-model.md#43-full-text-search).
[ADR 0028](adr/0028-portable-search-tokenization.md) requires equality of indexed
and unindexed corpus results and an explicit index version for future boundary
changes.
