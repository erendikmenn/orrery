# orrery

orrery is an agent tracing and evaluation platform. Its first goal is parity with
the core of LangSmith: the official `langsmith` Python/JS SDKs and any
OpenTelemetry exporter should be able to send traces to orrery unchanged, and
those traces can then be searched, inspected, scored with feedback, collected
into datasets and evaluated in experiments.

Longer term, orrery is built to trace long-running autonomous "AI workers"
(spans that stay open for hours, heartbeats, multi-agent cross-process traces)
and to run calibrated decision-model evaluators on top of them.

> **Status: pre-alpha, private.** Nothing here is stable yet; APIs, schemas
> and storage layout will change without notice.

Milestones 2a and 2b provide trace search, trees, threads, stats and costs;
feedback and enforced configurations; versioned datasets with splits, tags and
attachments; SDK `evaluate()` experiments and comparison; native chat-target
experiments; LLM and sandboxed code evaluators with online rules; and annotation
queues with rubrics, reservations and human feedback. The Postgres job queue,
worker API, encrypted provider credentials and LLM proxy support these workflows.
The React UI has its shell, sign-in and the traces table, served by the binary at
`/` once `pnpm --dir ui build` has run; [docs/ui.md](docs/ui.md) says what is built.
For everything else, use the APIs and SDKs described below.

## Stack at a glance

| Area | Technology |
| --- | --- |
| Data plane and API | Rust (axum, tokio, tonic), one `orrery` binary with `--role all\|api\|ingest\|worker` |
| Trace storage | ClickHouse (event model: runs are sequences of start/update/end events) |
| Metadata and job queue | Postgres |
| Blob store | `object_store` (local filesystem, or S3 and S3-compatible services) |
| Eval workers | Python 3.12 + uv |
| UI | React 19 + TypeScript + Vite, TanStack Router/Query/Table/Virtual, Tailwind CSS v4 |

## Repository layout

```
crates/   Rust workspace (core types, storage, metadata, ingest, API, server binary)
python/   uv workspace: eval worker and end-to-end tests
js/e2e/   end-to-end tests of the langsmith JS SDK (pnpm)
ui/       React single-page app (pnpm)
deploy/   docker compose for local ClickHouse + Postgres + SeaweedFS (S3)
scripts/  helper scripts (e.g. check.sh)
docs/     architecture, decision records and background research
```

## Getting started

Requirements: Rust 1.94+, Python 3.12 with uv, Node 26 with pnpm, Docker
and [just](https://github.com/casey/just).

```sh
just check     # install deps, lint, unit tests, build (what CI runs)
just dev-up    # start local ClickHouse + Postgres + SeaweedFS (S3)
just run       # run orrery with every role in one process on 127.0.0.1:8484,
               # supervising a local eval worker (python/worker)
just ui-dev    # start the UI dev server
```

### Sending traces

With `just run` (local mode: no API key needed on loopback):

```sh
# The langsmith SDKs, unchanged
export LANGSMITH_ENDPOINT=http://127.0.0.1:8484/langsmith LANGSMITH_TRACING=true

# Any OpenTelemetry exporter: OTLP/HTTP (protobuf or JSON) ...
export OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:8484
# ... or OTLP/gRPC
export OTEL_EXPORTER_OTLP_TRACES_ENDPOINT=http://127.0.0.1:4317 OTEL_EXPORTER_OTLP_TRACES_PROTOCOL=grpc
# Optional: the project of the spans (else `default`)
export OTEL_EXPORTER_OTLP_HEADERS=Langsmith-Project=my-project
```

OTLP spans with OpenTelemetry GenAI, OpenInference, LangSmith, Langfuse or
Traceloop attributes are normalized into runs; outside local mode, send an
orrery API key as `x-api-key` or `Authorization: Bearer`.

### Reading traces

The langsmith SDKs read back through `/langsmith` (`read_run`, `list_runs`,
projects). orrery's own API, which the UI uses, is `/api/v1`, specified in
[api/openapi.yaml](api/openapi.yaml):

```sh
curl -s http://127.0.0.1:8484/api/v1/projects
curl -s http://127.0.0.1:8484/api/v1/runs/query -H 'Content-Type: application/json' -d '{
  "project_ids": ["<project id>"],
  "time_range": {"from": "2026-10-27T00:00:00Z", "to": "2026-10-29T00:00:00Z"},
  "filter": {"op": "eq", "field": "run_type", "value": "llm"}, "search": "refund"
}'
curl -s http://127.0.0.1:8484/api/v1/traces/<trace id>
```

### Provider credentials and the eval worker

Evaluation jobs run in the Python worker (`python/worker`), which
`just run` starts and supervises with a worker token only that process
accepts. Provider keys stay in orrery: they are stored encrypted under
`ORRERY_MASTER_KEY` (a base64 256-bit key) and every LLM call of a job goes
through orrery's proxy.

```sh
export ORRERY_MASTER_KEY="$(head -c 32 /dev/urandom | base64)"  # keep it: it decrypts the stored keys
just run
curl -s http://127.0.0.1:8484/api/v1/provider-credentials -H 'Content-Type: application/json' -d '{
  "name": "openrouter", "base_url": "https://openrouter.ai/api/v1",
  "api_key": "<your key>", "default_model": "anthropic/claude-haiku-5.5"
}'
# A connection test that runs as a job of the worker, through the proxy
curl -s http://127.0.0.1:8484/api/v1/provider-credentials/<id>/test \
  -H 'Content-Type: application/json' -d '{"through_worker": true}'
curl -s http://127.0.0.1:8484/api/v1/jobs/<job id>
```

Evaluators run on the worker too: an LLM-as-judge through the proxy, or
Python code in a sandboxed subprocess. A rule runs one on the runs of a
project (or on every experiment of a dataset) as they arrive, sampled,
and can backfill past runs; the feedback points at the evaluator's own
run in the `evaluators` project, with its tokens and cost.

```sh
curl -s http://127.0.0.1:8484/api/v1/evaluators -H 'Content-Type: application/json' -d '{
  "name": "correctness", "kind": "llm_judge", "provider_credential_id": "<id>",
  "config": {"model": "anthropic/claude-haiku-5.5", "max_tokens": 200,
    "messages": [{"role": "user", "content": "Q: {{inputs.question}}\nA: {{outputs.answer}}\nIs A correct?"}],
    "output_schema": {"type": "object", "properties": {
      "reasoning": {"type": "string"}, "correct": {"type": "boolean"}}},
    "comment_field": "reasoning"}
}'
curl -s http://127.0.0.1:8484/api/v1/evaluator-rules -H 'Content-Type: application/json' -d '{
  "name": "online correctness", "evaluator_id": "<id>", "target_kind": "project",
  "project_id": "<project id>", "sampling_rate": 0.1
}'
```

To supervise the worker when running the binary directly (after `uv sync
--directory python --locked`):

```sh
ORRERY_WORKER_COMMAND='uv run --directory python --locked --no-sync orrery-worker' \
  cargo run -p orrery-server -- --role all
```

The direct binary leaves Python workers external when `ORRERY_WORKER_COMMAND`
is unset. `just run` sets it automatically. Local blobs default to the filesystem;
compose's SeaweedFS service provides S3 at `127.0.0.1:18333` for S3 testing.

A worker on another machine or in a deployment needs a token from
`orrery admin create-worker-token --name <name>` (`ORRERY_WORKER_URL`,
`ORRERY_WORKER_TOKEN`; see [python/worker](python/worker/README.md)).

### Experiments and human review

`POST /api/v1/experiments` starts orrery's runner over a pinned dataset version
(`as_of` or tag), optionally restricted to splits. Supply an OpenAI-compatible
chat target, provider credential, repetitions, concurrency and evaluators.
Templates read example inputs; a missing variable records a failed target run.
Progress, cancellation and retry are available under `/api/v1/experiments`;
the same list, detail and comparison endpoints read SDK-created experiments.
See [the runner contract](docs/adr/0017-orrery-s-experiment-runner.md) and
[the 1,000-example benchmark](docs/benchmarks.md).

`/api/v1/annotation-queues` supports run or thread items, bulk run ids or a run
filter, rubric keys bound to feedback configs, progress and review submission.
`POST .../{queue_id}/items/next` reserves an item (15 minutes by default);
`POST .../{queue_id}/items/{item_id}/submit` completes or skips it. Reviews write
human/app feedback with reviewer and queue identity. Both LangSmith SDKs can
manage queues, membership and feedback configs through `/langsmith`.

Contributor and agent conventions (commit rules, checks, secrets policy) are in
[AGENTS.md](AGENTS.md). Read it before changing anything.

## Documentation

- [Architecture](docs/architecture.md): goals, components, request flows, data
  model and the open questions.
- [Architecture decision records](docs/adr/README.md): what was decided, why,
  and which alternatives were rejected.
- [Benchmarks](docs/benchmarks.md): ingest throughput and query latency
  (storage and HTTP), how to rerun them, and the decisions they back.
