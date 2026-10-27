# 0004. Postgres for metadata and the job queue

- **Status:** Accepted
- **Date:** 2026-10-27

## Context

Besides traces, orrery stores relational, transactional metadata:
organizations, workspaces, projects, API keys, datasets with versioned
examples, evaluators, evaluator rules, annotation queues, feedback
configurations, model prices and encrypted provider credentials. These need
constraints, foreign keys, transactions and cheap point reads, which is the
opposite of ClickHouse's strengths. Every competitor keeps this data in Postgres
or MySQL.

orrery also needs a job queue for evaluator work (online rules, experiments,
backfills). The research report found that evaluation cost is dominated by
external LLM calls throttled by each BYOK key's provider limits, so what
matters is not raw queue throughput but:

1. rate limits per (provider credential, model), ideally token-weighted;
2. fairness between tenants, so one tenant's backfill does not starve another;
3. retries that honor the provider's `Retry-After`;
4. idempotent result writes.

Hatchet (MIT, on Postgres) offers exactly these semantics: dynamic rate-limit
keys with token-weighted units, and `GROUP_ROUND_ROBIN` concurrency. None of the
leading platforms uses a heavyweight durable-execution engine for evaluation.
The default installation should not need a message broker, and local mode
should need as few services as possible. A SQLite local mode is deferred.

## Decision

- **Postgres 18 holds all metadata**, accessed with sqlx and versioned sqlx
  migrations owned by `orrery-meta`. Datasets and example revisions are
  versioned in Postgres; example payloads over 64 KiB are offloaded to the blob
  store. Trace data and feedback never go into Postgres ([ADR 0003](0003-clickhouse-with-an-event-model.md)).
- **The job queue is a set of Postgres tables** (`jobs`, `job_groups`,
  `rate_limit_buckets`) implemented in Rust in `orrery-queue`, copying
  Hatchet's semantics:
  - leases use `SELECT ... FOR UPDATE SKIP LOCKED`, with a lease expiry,
    worker heartbeats, and a reaper in the `worker` role that requeues expired
    leases;
  - fairness is round-robin across groups (the workspace), and within a group
    by priority class (interactive and online, then experiments, then
    backfills) and age;
  - token buckets per credential (requests) and per credential and model
    (tokens, debited with an estimate and corrected with the actual usage
    reported on completion) are checked in the lease transaction; a job whose
    bucket is empty is deferred to the refill time;
  - failures retry with exponential backoff and jitter, honoring a
    `Retry-After` reported by the worker; jobs end `succeeded` or `failed`;
  - a unique idempotency key per job makes enqueueing idempotent, and results
    written by a job use ids derived from that key;
  - `LISTEN/NOTIFY` wakes long-polling lease requests, with a polling fallback.
- **Python workers never connect to Postgres.** They lease, heartbeat and
  complete jobs through the worker API served by the `api` role, which runs the
  queue code. Enqueueing happens inside orrery (rule scheduler, experiment
  runner, API) in the same transaction as related metadata changes where
  needed (for example inserting jobs and advancing a rule's watermark).

## Consequences

- One transactional store for all metadata and the queue; no broker to run;
  standard managed offerings (RDS, Aurora) in AWS later.
- Queue state can change atomically with metadata, which removes a class of
  lost-or-duplicated-job bugs.
- Fairness and rate-limit logic exists once, in Rust, and the queue schema can
  evolve without coordinating with Python code. Workers need no database
  credentials, which also makes remote or sandboxed workers easier later.
- The extra HTTP hop for workers is negligible next to LLM latency.
- orrery owns the queue code and its bugs, instead of depending on Hatchet.
- Postgres has a write ceiling, and the token-bucket rows serialize leases per
  provider key. Both are fine at v1 volumes and are the first things to revisit
  at SaaS scale (sharded buckets, partitioned queues).
- A later SQLite local mode will need a second implementation of the lease
  query, since SQLite has no `SKIP LOCKED`.

## Alternatives considered

- **Run Hatchet itself** (MIT, Postgres-based). Rejected for v1: it adds an
  engine, an API server and optionally RabbitMQ to every installation, which
  conflicts with the single-binary goal. Its semantics are copied instead; it
  remains the fallback if the in-house queue proves too costly to maintain.
- **Temporal** (MIT). Rejected for evaluation jobs: four services plus a
  database to self-host, and evaluation units are short, single-step and
  idempotent. It stays a candidate for durable replay of long-running AI
  workers later.
- **DBOS** (MIT library). Rejected: no Rust library, and its checkpoint writes
  saturate Postgres under heavy load.
- **Redis with BullMQ or similar** (Langfuse's choice). Rejected: another
  stateful service, and fairness and rate limits would still have to be built
  by hand.
- **Kafka, SQS or another broker.** Rejected: no per-key fairness or dynamic
  rate limits, and either a heavy dependency (Kafka) or AWS-only (SQS).
- **Restate or Inngest.** Rejected on license grounds (BSL and SSPL servers;
  [ADR 0009](0009-dependency-license-policy-and-private-first-repo.md)).
- **MySQL** (Opik's choice). Rejected: both support `SKIP LOCKED`, but MySQL
  offers no advantage for this workload, while Postgres adds `LISTEN/NOTIFY`
  for waking workers and JSONB for job payloads.
- **Python workers dequeuing directly from Postgres.** Rejected: fairness and
  rate-limit logic would be duplicated in two languages, database credentials
  would spread to every worker, and the queue schema would become a
  cross-language contract.
