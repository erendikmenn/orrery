# 0002. Rust data plane, Python eval workers and a React UI

- **Status:** Accepted; partially superseded by [0010](0010-checked-in-contracts.md):
  the OpenAPI document is written by hand and checked in
  (`api/openapi.yaml`), not published by the Rust API
- **Date:** 2026-10-27

## Context

orrery has three very different workloads:

- **Data plane and API.** Ingest decodes protobuf, JSON and multipart bodies,
  decompresses zstd and gzip, buffers events per tenant and writes batches;
  queries assemble large traces and aggregate. This is the "large live heap,
  latency-sensitive" pattern where garbage-collected runtimes show pauses
  (Discord's Go-to-Rust rewrite; Langfuse had to move body parsing and
  tokenization out of its Node.js web process into a separate worker; Opik's
  JVM service needs heap tuning). The later custom trace engine
  (DataFusion, Arrow, Parquet/Vortex, possibly Tantivy) is Rust-native and only
  reachable from other languages through FFI or a separate process.
- **Evaluation.** Evaluators call LLMs, run user-written Python, and later
  integrate Python libraries (ragas, deepeval, DSPy). Throughput is bounded by
  provider rate limits, not by CPU.
- **UI.** A data-heavy single-page app: virtualized tables, large trace trees,
  waterfalls, JSON viewers. Every competitor whose stack could be verified uses
  React.

The research report recommends Rust for the data plane and API, Python for
eval workers and SDK work, and TypeScript for the UI, and warns about Rust's
cost: slow compiles (27.9 % of 2025 Rust survey respondents call it a big
problem) and pre-1.0 crates (axum 0.8, opentelemetry-rust 0.33).

Local mode should be a single command, and the cloud deployment should run the
same artifacts.

## Decision

- **Rust** (stable 1.94, edition 2024) for the data plane and every HTTP/gRPC
  API, as a Cargo workspace of small crates (`orrery-core`, `-storage`,
  `-meta`, `-blob`, `-ingest`, `-api`, `-queue`, `-server`). Core libraries:
  tokio, axum, tonic, `opentelemetry-proto`, the official `clickhouse` crate,
  sqlx, `object_store`, `tracing`. Everything ships as one binary, `orrery`,
  with `--role all|api|ingest|worker`; `all` is local mode. The job queue
  semantics (fairness, rate limits, leases) are implemented here too
  ([ADR 0004](0004-postgres-for-metadata-and-the-job-queue.md)).
- **Python 3.12 with uv** for the evaluation worker (`orrery-worker`) and the
  end-to-end tests. The worker executes evaluator work only: LLM-as-judge, code
  evaluators, experiment targets, and later decision models. It talks to
  orrery exclusively over HTTP (the worker API to lease jobs, the normal APIs
  to read runs and write feedback and evaluator runs) and never connects to
  Postgres or ClickHouse.
- **React 19 + TypeScript + Vite** for the UI, as a static SPA with TanStack
  Router, Query, Table and Virtual and Tailwind CSS v4. API types are generated
  from the OpenAPI document that the Rust API publishes. The built assets are
  served by the Rust binary; there is no Node.js server at runtime.
- The contracts between the languages are explicit and tested: OpenAPI between
  Rust and the UI, the worker API between Rust and Python, and the LangSmith and
  OTLP wire formats between SDKs and Rust (end-to-end tests, [ADR 0008](0008-testing-with-real-containers-and-openrouter.md)).

## Consequences

- Ingest and query paths have no GC pauses, and a future embedded engine
  (DataFusion and friends) can live in the same process.
- One binary keeps local mode simple and lets the cloud split roles without
  separate codebases.
- Evaluator code can use the Python ecosystem directly, and contributors to
  the worker or the UI do not need to build Rust.
- Three toolchains (cargo, uv, pnpm) must be installed locally and in CI;
  `just` and `scripts/check.sh` hide the differences.
- Rust compile times slow down iteration; small crates and incremental builds
  mitigate this. Pre-1.0 Rust crates are pinned in `Cargo.lock`, and upgrades
  are planned work rather than drive-by changes.
- Some logic exists twice in different languages (for example the evaluator's
  view of runs and the API's), so cross-language behavior must be covered by
  end-to-end tests.

## Alternatives considered

- **Go for the data plane and API.** Go 1.26's default Green Tea GC narrows
  the gap, and Go is a credible ingest language. Rejected because the future
  query engine must be Rust anyway; splitting the data plane across Go and Rust
  adds expertise cost without a gain.
- **TypeScript/Node.js backend** (Langfuse's choice). Rejected: CPU-heavy
  parsing blocks the event loop (Langfuse had to add a separate worker), and the
  runtime's memory footprint is larger for the same ingest load.
- **Java/JVM backend** (Opik's choice). Rejected: heap tuning burden and lower
  single-node ingest throughput (around 3,000 events/s reported by Opik).
- **Python backend** (Phoenix's choice). Rejected: Phoenix accepts a scale
  ceiling and is not optimized for hundreds of millions of spans.
- **Built-in evaluators in Rust workers, Python only for ecosystem
  evaluators** (the research report's suggestion). Deferred: v1 has a single
  evaluator runtime to build and test. Rust-side evaluators (deterministic
  checks, decision-model calls) can be added later behind the same queue.
- **Next.js or another server-rendered framework for the UI.** Rejected: it
  adds a Node.js server to every deployment, while a static SPA can be served
  by the Rust binary.
- **Solid or Svelte instead of React.** Rejected: faster in DOM
  micro-benchmarks, but virtualization and canvas rendering remove most of the
  difference for this UI, and React's ecosystem (TanStack, component
  libraries, contributors) is larger.
