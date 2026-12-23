# Canonical data model

> **Status:** contract for v1, 2026-10-27. Every ingest path (LangSmith,
> OTLP), every query path (orrery API, LangSmith-compatible reads, the
> worker) and every storage engine implements this model. The ClickHouse
> schema in [`crates/orrery-storage/migrations/`](../../crates/orrery-storage/migrations/)
> and the Postgres schema in [`crates/orrery-meta/migrations/`](../../crates/orrery-meta/migrations/)
> implement it; their integration tests
> ([`clickhouse_schema.rs`](../../crates/orrery-storage/tests/clickhouse_schema.rs),
> [`postgres_schema.rs`](../../crates/orrery-meta/tests/postgres_schema.rs))
> check the rules marked **(tested)**. The LangSmith wire format is in
> [langsmith-compat.md](langsmith-compat.md); orrery's own API in
> [api/openapi.yaml](../../api/openapi.yaml).

## 1. Overview

A **run** (an OTel span) is a unit of work in a **trace**. orrery never
updates a run in place: every create, update, end or heartbeat that a
producer sends becomes an immutable **run event**, and a run's current state
is the deterministic merge of its events ([section 5](#5-merge-semantics)).

| Data | Store | Tables |
| --- | --- | --- |
| Run events and merged run state | ClickHouse | `run_events`, `runs` (+ `runs_mv`), views `runs_merged`, `trace_runs` |
| Feedback | ClickHouse | `feedback_v2` |
| Run attachments (metadata) | ClickHouse | `run_attachments` |
| Payloads over 64 KiB, attachment bytes, the raw request archive | Blob store | [section 8](#8-payloads-offload-and-archive) |
| Tenancy, projects, datasets, examples, evaluators, rules, queues, credentials, jobs | Postgres | [section 12](#12-postgres-schema) |

## 2. Tenancy keys

- Hierarchy: organization > workspace > everything else. **A workspace is
  the tenant.** LangSmith's `tenant_id` is orrery's `workspace_id`.
- **ClickHouse:** every table has `workspace_id` as the first sort-key column,
  and every read is scoped by it. `runs_merged` and `trace_runs` are
  parameterized views that cannot be queried without a workspace id
  (tested: `tenants_do_not_leak`).
- **Postgres:** every tenant-owned row has `workspace_id` (tested), and
  references between tenant rows use composite foreign keys
  `(x_id, workspace_id) → x(id, workspace_id)`, so a row cannot point at
  another workspace's row (tested: `rows_cannot_reference_another_workspace`).
  Global rows (built-in model prices, global rate-limit buckets) have
  `workspace_id NULL`.
- **Blob store:** every key of tenant data starts with a kind and the
  workspace id ([section 8](#8-payloads-offload-and-archive)).
- Client-supplied ids (run ids, feedback ids, example ids, project ids) are
  unique per workspace, not globally: two workspaces may use the same run id
  (tested in ClickHouse) and the same example or project id (tested in
  Postgres, where `examples` and `projects` have the primary key
  `(id, workspace_id)`). So one workspace's ids can neither block another's
  nor reveal that they exist elsewhere.

## 3. Identity

### 3.1 Run identity

Shared timestamp inputs accept RFC 3339 offsets and compatibility naive UTC
`YYYY-MM-DDTHH:MM:SS[.digits]` (surrounding whitespace is trimmed). Naive values
never use the host timezone. Fractional precision finer than one microsecond is
discarded toward the containing microsecond, including before the Unix epoch
(`1969-12-31T23:59:59.999999999Z` becomes epoch microsecond -1).
This parser is shared by run/feedback timestamps, native timestamp request fields
(including query ranges and filters), and LangSmith timestamp reads/writes.
Dataset `as_of` additionally retains its separately documented tag/version and
Python datetime grammar; this rule does not redefine that grammar. Emitted
instants carry UTC `Z` and six fractional digits. OTLP's unsigned nanoseconds
use integer division by 1,000; LangSmith numeric timestamps remain epoch milliseconds.

Every event carries the run identity, and it is **immutable** for a run:

| Field | Type | Source |
| --- | --- | --- |
| `workspace_id` | UUID | The authenticated API key ([langsmith-compat.md 2.2](langsmith-compat.md#22-authentication)). |
| `project_id` | UUID | LangSmith: `session_id`, else `session_name` (created on first use), else the `default` project. OTLP: span attribute `langsmith.trace.session_id`, else `langsmith.trace.session_name`, else the `Langsmith-Project` request header (gRPC: `langsmith-project` metadata), else resource attribute `langsmith.project` or `orrery.project`, else `default`. Names follow the LangSmith rules (created on first use, at most 1,024 bytes, no NUL); a span whose session id is not a UUID or names no stored project, or whose name attribute is invalid, is rejected (OTLP partial success); an invalid header (one that is not UTF-8 included: a name may be any UTF-8 text) refuses the request (400, gRPC `INVALID_ARGUMENT`). |
| `trace_id` | UUID | LangSmith `trace_id`; OTLP trace id ([3.3](#33-otel-ids-and-langsmith-ids)). |
| `run_id` | UUID | LangSmith `id`; OTLP span id ([3.3](#33-otel-ids-and-langsmith-ids)). |
| `start_time` | DateTime64(6, UTC) | The timestamp of the **last segment of `dotted_order`** when present, else the `start_time` field, else (OTLP) `start_time_unix_nano` truncated to microseconds. |

- **Accepted `start_time` window:** `[received_at − 400 days, received_at + 1
  day]` (both bounds configurable). `start_time` comes from the producer and
  picks the month partition of every ClickHouse table, so an unbounded value
  creates arbitrary partitions, and one group-commit insert block that spans
  more than 100 months fails as a whole (`TOO_MANY_PARTS`, verified on 26.8),
  failing every request, of every tenant, in that commit. An event outside
  the window is rejected: dropped and logged in a LangSmith batch
  ([langsmith-compat.md 2.5](langsmith-compat.md#25-validation-and-json-decoding)),
  422 for a single operation, a rejected span in OTLP partial success. Within
  the window a block spans at most 15 months. Imports and replays of older
  data split their insert blocks by partition.
- `start_time` and `project_id` are part of the `runs` sort key, so all events
  of a run must agree on them. They do by construction: the SDKs copy them
  from the run tree into every operation, and `dotted_order` never changes.
- An event that carries its full identity is stored as is; orrery does **not**
  look up stored identity for it (no read on the hot ingest path). OTLP spans
  and LangSmith `post` operations always carry it (a `post` without a project
  belongs to `default`).
- An event without full identity is completed from the run's stored
  identity: the same request's `post` of the run, then the in-process
  identity cache, then `run_events` by `run_id` through the `idx_run_id`
  bloom filter. Two cases:
  - a non-batched `PATCH /runs/{id}` without `trace_id`/`dotted_order`: an
    unknown run is rejected with 404;
  - a LangSmith `patch` without `session_id` and `session_name` (Python's
    `update_run` sends both as `null` unless the caller passes them, even
    when it batches the patch): its project is unknown, not `default`. An
    unknown run is deferred and resolved again at each group commit for up
    to 60 s of receive time, then written to `default` with a warning
    ([langsmith-compat.md 4.7](langsmith-compat.md#47-project-resolution)).
    Replay applies the same rule by receive time, so it resolves the same
    way. Only an update with `dotted_order` is deferred (its trace and
    start time are known); a batched update without it whose run is not
    stored is dropped.
- If a producer sends conflicting identity for one run id (for example a
  patch naming another project), the events form separate rows. This is a
  producer error; orrery never merges across identities and logs it. A
  patch racing a project deletion is not one: [LC 4.7](langsmith-compat.md#47-project-resolution)
  keeps it on the run's identity. The
  same happens when a deferred update without project is written to
  `default` while its create went to its project. Reads by run id (run
  detail, LangSmith `GET /runs/{id}`, a `POST /runs/query` by `id` without
  `session`) and trace reads then all show the same row: the one that holds
  the run's start, else the most recently changed one. Project-scoped lists
  (runs queries with `session`, statistics) show each project's row in that
  project.

### 3.2 Other identifiers

| Id | Rule |
| --- | --- |
| `request_id` | UUIDv7 assigned when an ingest request is received; recorded in the raw archive. |
| `seq` | UInt64 from a per-process hybrid clock: microseconds since the Unix epoch, bumped by one whenever it would not increase. A request with `n` operations reserves `n` consecutive values; operation `i` gets `base + i`. Recorded in the archive, so replay reproduces it. |
| `event_id` | UUIDv5 in the namespace `6b1d3c6e-6f72-7265-7279-2d6576656e74` of the 20 bytes `request_id ‖ i` (`i` as big-endian u32). Deterministic, so replaying the archive reproduces identical events. |
| Organizations, workspaces, projects, datasets, examples, evaluators, rules, queues, credentials, keys, jobs | UUIDv7 generated by orrery (`uuidv7()` in Postgres 18), except where the LangSmith SDK supplies one: session ids (Python), example ids, feedback ids. |
| Feedback written by a job | UUIDv5 in the namespace `6b1d3c6e-6f72-7265-7279-2d6665656462` of `"<job idempotency key>/<feedback key>"`, so a retried job overwrites instead of duplicating. |
| Evaluator runs written by a job | The root (and trace): UUIDv5 in the namespace of feedback ids of `"<job idempotency key>/run"`, starting at the job's first lease (`first_leased_at`), so every attempt writes the same run identity; each LLM call of each attempt is a child with a fresh UUIDv7. |

### 3.3 OTel ids and LangSmith ids

A deterministic mapping in both directions, compatible with the LangSmith
SDK's own mapping (`langsmith/_internal/_otel_utils.py`, which sets
`trace_id = UUID bits` and `span_id = first 8 bytes of the run UUID`):

**OTel → orrery** (ingest; a bijection on valid OTel id pairs):

```
trace_id (UUID) = otel_trace_id                         (the same 16 bytes)
run_id   (UUID) = otel_span_id ‖ otel_trace_id[8..16]   (8 + 8 bytes)
parent_run_id   = otel_parent_span_id ‖ otel_trace_id[8..16]   (when the parent span id is set)
```

**orrery → OTel** (export, display, links; total):

```
otel_trace_id = trace_id bytes
otel_span_id  = run_id[0..8]
```

Properties:

- OTel → orrery → OTel is the identity, so raw OTel ids need no columns:
  they are recomputed (`hex(trace_id)`, `hex(run_id[0..8])`).
- A span whose ids the LangSmith SDK derived from a root run's UUID
  (`trace_id = run_id`) maps back to that `run_id`. In practice the SDK
  (0.14.13) starts each root span in the current OTel context, so in OTel
  mode its spans carry fresh OTel ids and their runs get ids from them, not
  the SDK's run UUIDs; and a non-root run could never map back (the span id
  keeps only half of the run id). Pointing the SDK's hybrid mode entirely at
  orrery is therefore unsupported: it stores each run twice
  ([langsmith-compat.md 4.9](langsmith-compat.md#49-otel-mode)).
- The resulting UUIDs need not have RFC 9562 version or variant bits; UUID
  columns store any 128 bits.
- An all-zero OTel trace id or span id is invalid: the span is rejected and
  reported through OTLP partial success (`invalid_id`), as is a parent span
  id of another length than 0 or 8 bytes. An empty or all-zero parent span
  id makes a root.
- Span links store `{trace_id, run_id, attributes}` with the same mapping.
- A UUID is shown in OTel form as 32 lowercase hex digits (trace) or 16 (span).

## 4. The run

### 4.1 Fields

Every field below is nullable in an event: NULL (for arrays and maps,
`*_set = 0`) means "this event does not provide it". The "runs" column says
where the merged value is available: **L** = `runs` / `runs_merged` (list
queries), **D** = `trace_runs` (trace and run detail).

| Field | ClickHouse type | In | LangSmith source | OTLP source (first present wins) |
| --- | --- | --- | --- | --- |
| `name` | `Nullable(String)` | L D | `name` | `langsmith.trace.name`, `traceloop.entity.name`, `langfuse.trace.name` (roots), span `name` |
| `run_type` | `LowCardinality(Nullable(String))` | L D | `run_type` | [4.2](#42-run-types) |
| `parent_run_id` | `Nullable(UUID)` | L D | `parent_run_id` | parent span id ([3.3](#33-otel-ids-and-langsmith-ids)) |
| `dotted_order` | `Nullable(String)` | L D | `dotted_order` | none; derived at read time ([section 6](#6-dotted_order)) |
| `end_time` | `Nullable(DateTime64(6, 'UTC'))` | L D | `end_time` (ISO 8601 or epoch ms) | `end_time_unix_nano` (0, an open span: not provided) |
| `first_token_time` | `Nullable(DateTime64(6, 'UTC'))` | L D | time of the first `new_token` event in `events` | `langfuse.observation.completion_start_time` (RFC 3339, also as JSON text), else the start plus `gen_ai.response.time_to_first_chunk` seconds, else plus `ai.response.msToFirstChunk` milliseconds, else, on a Claude Code span of [4.2](#42-run-types) rule 7, plus `ttft_ms` milliseconds |
| `reference_example_id` | `Nullable(UUID)` | L D | `reference_example_id` | `langsmith.reference_example_id`, `orrery.reference_example_id` |
| `thread_id` | `Nullable(String)` | L D | [section 7](#7-threads) | [section 7](#7-threads) |
| `model` | `LowCardinality(Nullable(String))` | L D | `extra.metadata.ls_model_name`, `extra.invocation_params.model`, `…model_name` | `langsmith.metadata.ls_model_name`, `gen_ai.response.model`, `gen_ai.request.model`, `llm.model_name`, `langfuse.observation.model.name`; on the model calls of [4.2](#42-run-types) rule 6, `ai.response.model`, `ai.model.id` |
| `provider` | `LowCardinality(Nullable(String))` | L D | `extra.metadata.ls_provider` | `langsmith.metadata.ls_provider`, `gen_ai.provider.name`, `gen_ai.system`, `llm.provider`, `llm.system`; on those model calls, `ai.model.provider` |
| `tags` + `tags_set` | `Array(LowCardinality(String))`, `UInt8` | L D | `tags` | `langsmith.span.tags`, `tag.tags`, `langfuse.trace.tags`: an array of strings, a JSON array as text, or comma-separated text (what the LangSmith exporter sends: `"a, b"`) |
| `metadata` + `metadata_set` | `Map(LowCardinality(String), String)`, `UInt8` | L D | top-level keys of `extra.metadata`: string values raw, other values as compact JSON, each value limited to 1,024 UTF-8 bytes, cut before an incomplete Unicode scalar (a filter index; the exact value stays in `extra`). Filters compare this truncated index text, which need not remain valid JSON | the index of the assembled metadata: the keys of `langsmith.metadata.*`, `langfuse.observation.metadata.*`, `langfuse.trace.metadata.*` (Langfuse sends every value as JSON text, strings included; parsed), `traceloop.association.properties.*`, `ai.telemetry.metadata.*`, then the objects of OpenInference `metadata` (JSON text) and older Langfuse SDKs' `langfuse.observation.metadata` / `langfuse.trace.metadata`; for a key two sources set, the earlier wins. A span that names a model also gets `ls_model_name` and `ls_provider` (unless sent), an agent (4.2) `ls_agent = "true"`. Always provided. |
| `inputs` + `inputs_ref` | `Nullable(String)` ×2 | D (L: `inputs_preview`) | `inputs` (JSON object) | the first of: `input.value` (parsed when `input.mime_type` is JSON, else `{"input": value}`); `gen_ai.input.messages` + `gen_ai.system_instructions` → `{"messages": [...], "system": [...]}`; `gen_ai.prompt` (the LangSmith exporter's inputs as JSON text; also GenAI ≤ 1.26); indexed `gen_ai.prompt.{i}.*` (Traceloop) / `llm.input_messages.{i}.*` (OpenInference, `message.` wrappers removed) → `{"messages": [...]}`; `langfuse.observation.input`; `langfuse.trace.input` (roots); `traceloop.entity.input`; `gen_ai.tool.call.arguments`; `gen_ai.retrieval.query.text` → `{"query": text}`; span events: `gen_ai.client.inference.operation.details` (its message attributes), `gen_ai.content.prompt` (`gen_ai.prompt`), else the `gen_ai.{system,user,assistant,tool}.message` events as messages; then the Vercel AI SDK's `ai.prompt.messages`, `ai.prompt`, `ai.toolCall.args`, `ai.values`, `ai.value`. JSON text is parsed; an object is the payload, an array of objects with a `role` is `{"messages": [...]}`, anything else `{"input": value}` |
| `outputs` + `outputs_ref` | `Nullable(String)` ×2 | D (L: `outputs_preview`) | `outputs` | likewise, with `{"output": value}`: `output.value`; `gen_ai.output.messages` → `{"messages": [...]}`; `gen_ai.completion`; indexed `gen_ai.completion.{i}.*` / `llm.output_messages.{i}.*`; OpenInference `retrieval.documents.{i}.document.*` → `{"documents": [...]}`; `gen_ai.retrieval.documents`; `langfuse.observation.output`; `langfuse.trace.output` (roots); `traceloop.entity.output`; `gen_ai.tool.call.result`; span events: operation details, `gen_ai.content.completion` (`gen_ai.completion`), else `gen_ai.choice` events as assistant messages; then the Vercel AI SDK's `ai.response.text` (kept as text), `ai.response.object`, `ai.response.toolCalls`, `ai.toolCall.result` |
| `error` + `error_ref` | `Nullable(String)` ×2 | D (L: `error_preview`) | `error` (string) | status `ERROR`: `status.message`, else `"<exception.type>: <exception.message>"` of the last `exception` span event, else `"error"` |
| `events` + `events_ref` | `Nullable(String)` ×2 | D | `events` (JSON array) | span events as `[{"name", "time", "kwargs": <attributes>}]` |
| `extra` + `extra_ref` | `Nullable(String)` ×2 | D | `extra` (full object, `metadata` included) | `{"metadata": <the assembled metadata>, "invocation_params": ...}`; `invocation_params` from `llm.invocation_parameters` or `langfuse.observation.model.parameters` (JSON objects), else the `gen_ai.request.*` attributes other than the model, prefix removed |
| `serialized` + `serialized_ref` | `Nullable(String)` ×2 | D | `serialized` (llm and prompt runs only) | none |
| `prompt_tokens`, `completion_tokens`, `total_tokens` | `Nullable(UInt64)` | L D | [section 9](#9-tokens-and-cost) | [section 9](#9-tokens-and-cost) |
| `prompt_cost`, `completion_cost`, `total_cost` | `Nullable(Decimal(18, 9))` (USD) | L D | [section 9](#9-tokens-and-cost) | [section 9](#9-tokens-and-cost) |
| `usage_details` | `Nullable(String)` (JSON) | D | the whole `usage_metadata` object (token and cost details) | the usage in the shape of LangSmith's `usage_metadata` ([section 9](#9-tokens-and-cost)) |
| `attributes` | `Nullable(String)` (JSON) | D | none | `{"span": {...}, "resource": {...}, "scope": {"name", "version", "attributes", "dropped_attributes"}, "kind": "unspecified\|internal\|server\|client\|producer\|consumer", "trace_state": "...", "flags": n, "status": {"code": "unset\|ok\|error", "message"}, "dropped": {"attributes", "events", "links", "resource_attributes"}, "truncated": {"span": [keys], "resource": [keys], "scope": [keys]}, "redacted": {"span": [keys], "resource": [keys], "scope": [keys], "events": [keys], "links": [keys]}}`; keys whose value is empty or zero are left out. Attribute values: strings, booleans and integers as themselves, doubles as numbers (`"NaN"`, `"Infinity"`, `"-Infinity"` as strings), arrays and key-value lists as arrays and objects, bytes as base64, empty values as `null`; every string longer than 8 KiB is cut on a character boundary and its attribute listed under `truncated` (the archived request keeps it whole; content the rules map lives in the payload fields, which offload); redacted keys ([4.4](#44-personal-data)) are absent and listed by map under `redacted` |
| `links` | `Nullable(String)` (JSON) | D | none | `[{"trace_id", "run_id", "attributes"}]` (ids mapped as in [3.3](#33-otel-ids-and-langsmith-ids); links with invalid ids are left out; long attribute strings cut as in `attributes`) |
| attachments | `run_attachments` rows | | multipart `attachment.{run_id}.{name}` | none |

- Canonical payload JSON is compact UTF-8 (no `\uXXXX` escapes for non-ASCII),
  with object keys sorted in Unicode scalar order and the last duplicate key
  winning. Valid JSON number tokens are preserved exactly: `-0`, `1.0`, `1E+0`,
  extreme exponents and integers beyond UInt64 retain their spelling. NaN and
  Infinity tokens are rejected. This is structural canonicalization, not
  numeric equivalence.
- Customer JSON held as text keeps its tokens on every read: the payload
  fields, `usage_details`, `attributes` and `links`, example `inputs` and
  `outputs`, and feedback `value`, `correction`, `extra` and `source_metadata`.
  A new column that holds customer JSON as text follows this rule. A number
  read into a schema-typed field follows that field's rule instead: timestamps,
  token counts, the Decimal cost columns ([section 9](#9-tokens-and-cost)),
  model prices and configuration stored as text. Its JSON spelling is not
  contractual.
- An OTLP double has no lexeme. It is stored as the shortest text that
  round-trips its binary64 value (`1e-6`, `1000.0`, `1000000000000000.0`,
  `1e+16`), and the spelling of an OTLP/JSON `doubleValue` is not kept, so
  protobuf and JSON store the same bytes. A change of that spelling is a
  mapping change. An OTLP string carrying JSON uses the payload rule.
- Postgres jsonb metadata is structural JSON, not a lexical payload store. An
  integer that fits UInt64 or Int64 stays an integer, except `-0`. Every other
  number becomes the nearest binary64 value (`1e-200000` reads back `0.0`,
  integers past UInt64 are rounded), and a number whose nearest value is not
  finite, such as `1e400`, refuses the write or filter, naming the field.
  Filters convert their numbers the same way, so a filter can miss a row
  written before ADR 0036, which may hold a neighbouring value. Postgres
  `numeric` would expand exponents to digits or reject them. See
  [ADR 0024](../adr/0024-lossless-json-number-tokens.md) and
  [ADR 0036](../adr/0036-number-fidelity-by-store.md).
- Text derived from a token is lexical. The `metadata` map holds the compact
  JSON of non-string values and feedback stats group `value` by stored text,
  so `1e-6`, `1e-06` and `0.000001` are different metadata values and
  different labels. Only the feedback value filter compares numbers by value.
- In the source lists above, "first present" and "the first of" pass over a
  source whose value is `null` or an empty string: it counts as absent.
- The raw OTel attribute map is kept in `attributes`, except redacted keys
  ([4.4](#44-personal-data)), whatever the mapping extracted. Mapping rules are data-driven (tables of attribute
  names, in order, in `orrery-ingest`'s `otlp` module) and versioned per
  protocol (`otlp::MAPPING_RULES`, 9); an event's rule version is recorded
  in the archive envelope, and replay applies it, under the replay rule in
  [8.4](#84-raw-event-archive). Replaying old records under later rules is not
  implemented ([section 14](#14-open-items)).
  Explicit OpenInference attributes win over values inferred from
  `gen_ai.*`, and LangSmith's (the SDK's own values) over both. The rules from
  version 5 on read the Vercel AI SDK's `ai.*` attributes, which rank last; a
  record of an earlier version replays without them. Version 6 removes redacted
  keys before mapping ([4.4](#44-personal-data)); a binary older than version 6
  skips such a record rather than restore their values. The rules from version 7
  on apply the producer profiles of [4.2](#42-run-types) rule 7 and
  [section 9](#9-tokens-and-cost); a record of an earlier version replays without
  them. From version 8 on a delay in seconds or milliseconds
  (`gen_ai.response.time_to_first_chunk`, `ai.response.msToFirstChunk`, `ttft_ms`)
  is the decimal number its value spells, the shortest form that reads back as
  the same binary64, truncated to whole microseconds: 1001 ms and 1.001 s are
  1,001,000 µs. Earlier versions multiplied in binary64 and truncated, which put
  95 of the whole milliseconds below 5 s, such as 1001, one microsecond short; a
  record of an earlier version replays with that arithmetic. From version 9 on an
  AI SDK embedding's `ai.usage.tokens` is read only when `gen_ai.usage.input_tokens`,
  `gen_ai.usage.prompt_tokens` and `llm.token_count.prompt` give no count, the order
  of [section 9](#9-tokens-and-cost); earlier versions read it in place of
  `gen_ai.usage.input_tokens`, ahead of the other two, and replay so.
- Attribute values are read from the span; repeated keys keep their last
  value. Text that is not UTF-8 is decoded with U+FFFD (OTLP protobuf and
  JSON alike), so one bad string never refuses a request.
- The rules were checked against exports captured from the instrumentations
  themselves (`crates/orrery-ingest/fixtures/otlp/`: the OpenTelemetry
  OpenAI instrumentation with the latest GenAI conventions, OpenInference,
  Langfuse 5, Traceloop 0.62 (OpenAI and Ollama), the langsmith SDK's
  OTel mode, and the native exports of Claude Code 2.1.291 and 2.1.319 and
  Codex 0.166.0-alpha.6 and 0.167.0, with personal values removed).
- Run fields not listed (LangSmith `manifest_id`, `app_path`, `in_dataset`,
  `child_run_ids`) are derived or not stored.

### 4.2 Run types

`run_type` is an open lowercase string. LangSmith values (`llm`, `chain`,
`tool`, `retriever`, `embedding`, `prompt`, `parser`) are stored as sent.
For OTLP spans the first rule that applies wins:

1. `langsmith.span.kind` (the LangSmith OTel exporter), as is.
2. `openinference.span.kind`: `LLM`→`llm`, `CHAIN`→`chain`, `TOOL`→`tool`,
   `RETRIEVER`→`retriever`, `EMBEDDING`→`embedding`, `PROMPT`→`prompt`,
   `AGENT`→`chain` (with `metadata.ls_agent = "true"`), `RERANKER`,
   `GUARDRAIL`, `EVALUATOR`, `DECISION` → lowercased (`decision` is the
   reserved type for decision-model evaluators).
3. `gen_ai.operation.name`: `chat`, `text_completion`, `generate_content` →
   `llm`; `embeddings` → `embedding`; `execute_tool` → `tool`;
   `retrieval` → `retriever`; `invoke_agent` → `chain` (an agent, like
   OpenInference `AGENT`); `create_agent`, `invoke_workflow`, `plan` →
   `chain`; other operations fall through.
4. `traceloop.span.kind`: `workflow`, `task`, `agent` → `chain`; `tool` →
   `tool`; then Traceloop's `llm.request.type` (set by its model
   instrumentations instead of `gen_ai.operation.name`): `chat`,
   `completion` → `llm`, `embedding` → `embedding`, `rerank` → `reranker`.
5. `langfuse.observation.type`: `generation` → `llm`, `embedding` →
   `embedding`, `tool` → `tool`, `retriever` → `retriever`, anything else →
   `chain`.
6. `ai.operationId` (the Vercel AI SDK): a model call
   (`ai.generateText.doGenerate`, `ai.streamText.doStream`,
   `ai.generateObject.doGenerate`, `ai.streamObject.doStream`) → `llm`;
   `ai.embed.doEmbed`, `ai.embedMany.doEmbed` → `embedding`; `ai.toolCall` →
   `tool`. The operations around them (`ai.generateText` and so on) repeat
   their calls' usage as `ai.usage.*` and stay `chain`, so they count nothing
   twice. This rule types every span with an `ai.operationId`: any other
   operation is `chain` here, before rule 7.
7. A producer profile (mapping rules 7 on): a span that no earlier rule typed
   and that matches a row below is `llm`.

   | Producer | A span matches when |
   | --- | --- |
   | Claude Code | its instrumentation scope is `com.anthropic.claude_code.tracing` and `span.type` is `llm_request` |
   | Codex | `codex.usage.total_tokens` holds a count ([section 9](#9-tokens-and-cost)) |

   Usage or a model name alone never makes a model call, because a wrapper can
   carry both: pydantic-ai 1.0's `agent run` sets its calls' summed
   `gen_ai.usage.*` with no operation name or agent attribute, and ADK's legacy
   `call_llm` carries usage and a model around a `generate_content` span that
   carries them too. Ingest cannot see a span's children, so counting such a
   span would silently double its tokens. A row is added only from a captured
   export that shows the span's nesting, under a new rules version
   ([ADR 0037](../adr/0037-producer-profiles-for-model-calls.md)). An earlier
   rule wins, so a row retires itself when its producer adopts operation names.
8. Otherwise `chain`. A live span that reaches this rule with a token count
   ([section 9](#9-tokens-and-cost)) is counted in
   `ingest_unmapped_usage_spans_total`; its usage stays in `usage_details` and
   no total changes. A replay counts nothing.

### 4.3 Full-text search

- Indexed text: the `inputs`, `outputs` and `error` columns of `run_events`
  (the full canonical JSON when inline, the 8 KiB preview when offloaded),
  each through a ClickHouse text index (tokenizer `splitByNonAlpha`).
- **Portable token boundaries v1:** ASCII letters and digits plus every
  non-ASCII Unicode scalar form maximal tokens. ASCII non-alphanumerics
  (including underscore) delimit. Non-ASCII punctuation, NBSP, combining marks,
  CJK and emoji remain inside a token; this intentionally is not Unicode word
  segmentation. Apply the fold below before splitting. Accents remain
  significant, normalization does not combine decomposed sequences, and ß is
  not `ss`. [ADR 0028](../adr/0028-portable-search-tokenization.md) records the
  index compatibility requirement.
- **Search fold:** the index is built on, and every query applies to both
  the column and the search text, the same expression:
  `lowerUTF8(replaceAll(replaceAll(x, 'İ', 'I'), 'ı', 'i'))` (with
  `ifNull(col, '')` for the column). The query passes the folded search text
  as a string, which the index tokenizer splits into tokens:
  `hasAllTokens(<fold(col)>, <fold(query)>)` ("all words"), `hasAnyTokens`
  for "any word". The column expression must be written exactly as in the
  index definition, or the index is not used. A run matches a search when
  all its tokens appear in one of its `inputs`, `outputs` or `error` (each
  column is matched on its own).
- Matching is therefore case-insensitive for non-ASCII text, and the result
  does not depend on whether the planner uses the index (tested with
  Turkish and German text, uppercase needles and `use_skip_indexes = 0`).
- Turkish: `İ`/`I` and `ı`/`i` are folded together (so `IŞIK`, `ışık` and
  `işik` match each other); `lowerUTF8` alone would turn `İ` into `i̇` (with a
  combining dot) and never match `i`. No other folding: `ß` does not match
  `ss`, and accents are significant (`über` does not match `uber`).
- **Access path.** `run_events` is sorted by `(workspace_id, trace_id, …)`
  and trace ids are random (OTel) or not time-ordered under ClickHouse's
  UUID comparison (UUIDv7), so a project's hour is spread over its whole
  month partition, and granule-level minmax or bloom indexes on
  `start_time` / `project_id` prune nothing there (measured: 47 of 47
  granules after a merge). A search over a project and time range therefore
  first takes the candidate trace ids from `runs` (primary key on project
  and `start_time`) and reads `run_events` with
  `trace_id IN (<candidates>)` (its sort-key prefix) plus the text predicate
  (tested: at most one granule per candidate trace instead of the
  partition).
- A match can come from an older event whose value was later overwritten
  (rare; accepted, [architecture 6.4](../architecture.md#64-clickhouse-layout)).

### 4.4 Personal data

([ADR 0034](../adr/0034-personal-data-redaction-and-erasure.md).)

**Customer content.** Everything a client sends or a user enters is customer
content, including run fields, attributes, links, attachments, project names,
feedback and examples. Any of it may hold personal data. Ingest never refuses
a request for that reason. Orrery does not classify values; it classifies
attribute keys only, as below, and promises no field is free of personal data.
Customer content is readable only with credentials of its workspace. The server
writes none of it to log lines, metrics or error responses (a test captures
every log line at the finest level and the metrics while requests carry a canary
value); it reaches a model provider only through an evaluator or runner the
workspace configured, as that template's variables, and `attributes` is not a
template variable.

**Redaction.** On every `otlp-*` archive protocol, including
`POST /langsmith/otel/v1/traces`, ingest removes from span, resource, scope,
span event and span link attributes every top-level key in the workspace's
effective set, before any mapping. The effective set is `default_redacted` of
[identity-attributes-v1.json](identity-attributes-v1.json), minus the policy's
`keep_keys`, plus its `drop_keys`. Matching is exact and case-sensitive on the
whole key. Values are never inspected, so the same value under another key,
inside a key-value list or in a payload is kept: the guarantee is that the
attribute is not stored, not that its value appears nowhere. A removed attribute
feeds no field and appears in no ClickHouse row, payload blob, API response or
job. Its key is listed under `attributes.redacted` by map, left out when empty.
Removing an attribute a field maps from leaves that field unset: `thread_id`
for `session.id`. LangSmith JSON and multipart protocols are not filtered,
because the client states each field and the SDK has its own hiding options.

`keep_keys` may name only `default_redacted` keys. `drop_keys` holds at most 64
keys of at most 128 bytes and may not name a `reserved` key: those carry project
routing, identity, experiment links, model, provider and usage. The names the
producer profiles of [4.2](#42-run-types) rule 7 read are not reserved, since they
are generic (`span.type`, `input_tokens`); a policy that drops one leaves what it
gives unknown. Only an admin
principal changes a policy, and every change is kept with who made it. A change
applies to requests received afterwards, within 10 seconds while the metadata
store is reachable, and never alters stored rows. When the store is unreachable,
ingest uses the last policy it read without its `keep_keys`; with no policy
read yet it answers 503 before archiving. It never falls back to fewer
removals.

**Pseudonymous identifiers.** `user.id`, `session.id` and `organization.id`
are personal data under this section but are kept by default: `user.id` is
application-chosen, `session.id` names a thread. Under a gateway sign-in Claude
Code's `user.id` is the identity provider's subject; operators there should add
it to `drop_keys`.

**Deleting traces.** An admin principal deletes traces of a project
(`POST /api/v1/traces/delete`, or LangSmith's `POST /runs/delete`). Before the
answer, orrery records a fence in Postgres and writes a tombstone. From then
on, in every project of the workspace, every event, feedback write and job read
or write for a fenced trace is dropped or refused, and drops are counted as
`trace_deleted`; replay honours the tombstone whatever the receive order. A
feedback write that names only a run is refused the same way, by the run's own
id once the pass has recorded the runs of the trace (`deleted_runs`, re-applied
from the tombstone after a restore), and by the trace id for a root run. A
worker pass removes the trace from `run_events`, `runs`, `run_attachments` and
`feedback_v2` with synchronous ClickHouse mutations and deletes its payload and
attachment blobs, and repeats once an hour later. Within 15 minutes of the
answer while ClickHouse is healthy the rows are gone (measured: a 1,000-trace
mutation on 2,000,000 rows and 14 parts took 3 s; the first pass waits a 2 minute
settle). A delete with more runs than one ClickHouse parameter can hold is read
and removed in lists of 2,000 run ids, one mutation per list; that has not been
measured at scale. Also removed: its annotation queue items, the edits an agent
was to be replayed from (`agent_replays`; tested), the judge traces of its
feedback (a `source_run_id` that is the trace of an orrery job; a source run a
client set is left alone), and the traces of jobs that named it.
Queued jobs naming it are cancelled. Dataset examples made from it are
retained, as a separate customer copy; `source_run_id` stays as a bare id.
So are the traces an agent wrote when it was replayed from it: they hold copies
of its answers, and are deleted as traces of their own.
Deleting a project alone stays a fence, not erasure
([12.1](#121-deletion-fences-and-retained-history)). V1 has no deletion by
attribute or metadata. A delete may name a project that was already deleted.
Ids with stored runs only in another project are ignored; ids with no stored
run are fenced, so a late span cannot create them.

**Erasing a workspace.** `orrery admin erase-workspace --workspace <id> --yes`
refuses new requests of the workspace (revoking its API keys and cancelling its
jobs, which ends their leases and job keys; a local-mode deployment has no keys to
revoke), writes `erasures/v1/{workspace_id}.json`, waits 2 minutes for requests in
flight, refuses again anything created meanwhile, then removes its ClickHouse
rows, its `archive/`, `tombstones/`, `payloads/`, `attachments/`, `examples/` and
fresh-replay payload prefixes, and its Postgres rows (every table cascades from
the workspace). The marker holds only the id and time. After a crash or a
restore the worker finishes or repeats the erasure from the marker, at start
and hourly, as it does for the deletions below; once the workspace's Postgres row
is gone the same hourly pass still removes rows or blobs that a restored store, or
a writer that had a request in flight, left under the erased id.

**Crypto-shredding.** `orrery admin shred-workspace-keys` destroys provider
credential secrets only. Traces are not encrypted under those keys, and shredding
erases no trace data. A shred writes `tombstones/v1/{workspace_id}/shred-{uuid}.json`
before it is acknowledged. After a restore the worker re-shreds keys created
before that time, never later ones, and rebuilds the trace fence from the
tombstones, removing again any rows of a tombstoned trace the restore brought
back.

**Scrub.** A worker pass runs daily. After `ORRERY_ARCHIVE_SCRUB_AFTER_DAYS`
(1-30, default 7), the value of each key in `redacted_keys` is removed from a
record's archived bytes, its key kept so an in-place replay lists it under
`attributes.redacted` and writes the same row. At the same pass the operations
of tombstoned traces are removed from the archive whatever their age, through the
hours their tombstones list (the receive hours of their events and, from each
feedback row's creation to its last change, of their feedback); a record
archived after the deletion is reached at its age, up to the delay later. A
record wholly covered is removed. Otherwise an
OTLP span keeps its position and its ids only; a LangSmith batch keeps a stub
in place of a covered operation, and a multipart body keeps every part with
empty bytes, because attachment keys use the part index and operation indexes
follow main parts. Every other byte stays, so `seq`, `event_id`, attachment keys
and unknown fields survive; a scrubbed body is stored decoded, with
`content_encoding` left out, `scrubbed: true` once its redacted values are
gone, and the removed positions in `scrubbed_ops` (replay skips them). Single-operation records of a covered run
and `orrery-feedback` records of a covered trace are removed, as are LangSmith
feedback updates and deletes of a covered trace's feedback; a covered feedback
part of a multipart body keeps a stub with its ids, so a replay still counts it. A segment is replaced, by one put, only after both versions were decoded
and compared. A record that fails the comparison stays as it was, and a segment
that cannot be read stays too; each is counted in
`orrery_archive_scrub_failed_total`, and its hour is visited again on every pass
until a pass finishes it, so the bound does not hold for it until then. One
such failure stops neither the pass nor another workspace. Copies in bucket versions, object lock or backups are outside
orrery.

**Archive.** A record keeps its request as received until the scrub, redacted
keys included. No
API serves the archive; only `orrery replay` and operators of the blob store
read it. `redacted_keys` in the envelope lists the keys actually removed from
that request. Replay removes exactly those; replay into fresh tables removes
those plus the current effective set ([8.4](#84-raw-event-archive)). Replay
never restores a redacted value. Tightening a policy does not touch stored
rows; they change only through a replay into fresh tables.

## 5. Merge semantics

### 5.1 Event kinds

| Kind | Produced by |
| --- | --- |
| `start` | A LangSmith create (`POST /runs`, a `post` operation), even when it also carries `end_time` (a coalesced or complete run). |
| `update` | A LangSmith update that does not set `end_time` (the SDKs always set it, so this comes from other clients). |
| `end` | A LangSmith update that sets `end_time`; every ended OTLP span (OTel exports completed spans, so one span is one event carrying every field). An OTLP span without an end (`end_time_unix_nano` 0, what an in-progress exporter sends) is a `start` event carrying every field it has. |
| `heartbeat` | Reserved for long-running runs: the run identity, the producer's time, optionally a partial snapshot (outputs or token usage so far). Sets `last_heartbeat_at`. Snapshot values are provisional: they rank below every `start`, `update` and `end` ([5.3](#53-the-rule)). |

The kind enters the merge only through the merge key ([5.3](#53-the-rule)):
heartbeats rank below other events, and at equal `event_time` an `end` beats
an `update`, which beats a `start`. It also feeds `has_start` (any normalized start was received, including
an open OTLP span, used for LangSmith 409 detection) and `last_heartbeat_at`.

A single LangSmith create colliding with an existing normalized start, including
an open OTLP span with the same run ID, returns 409. An end-only OTLP span does
not itself reserve the create; batch duplicate handling uses the same start flag.

### 5.2 Event time

`event_time` orders events. It is the producer's time for the change the
event describes:

- the operation's `end_time` if it sets one (LangSmith update or a create
  that carries `end_time`; every OTLP span);
- else, for a create, the run's `start_time`;
- else (an update without `end_time`), the server receive time
  `received_at`;
- for a heartbeat, the heartbeat's producer time.

**Never before the start:** for every event other than a `start`,
`event_time = max(event_time, start_time)` (the run's identity start time).
The JS SDK sends `start_time` as the millisecond time plus a per-run counter
as microseconds (`run_trees.js › getMicrosecondPrecisionDatestring`) and
`end_time` in whole milliseconds, so a JS run that ends within the
millisecond it started has `end_time < start_time`. Its end is then ordered
at the start's time and wins the tie by phase ([5.3](#53-the-rule)) instead
of losing to the start for the fields both send (`name`, `tags`, `extra`).

**Clock skew:** every producer time used above (including the `start_time`
of the previous rule) is clamped: `min(producer_time, received_at + 5 minutes)`.
A producer clock running ahead cannot pin a run's state into the future and
make later server-timestamped updates lose. The stored field values (for
example `end_time`) are never altered; only the ordering key is clamped. A
producer clock running behind can make its events lose to server-timestamped
updates of the same fields; the SDKs never send server-timestamped updates
(every patch sets `end_time`), so this only affects hand-written clients.

### 5.3 The rule

For each field, the merged value is **the value from the event with the
greatest merge key among the events that provide the field** (field-level
last-writer-wins). The merge key is compared lexicographically:

| Component | Value |
| --- | --- |
| `precedence` | 0 for a `heartbeat`, 1 for every other kind |
| `event_time` | [5.2](#52-event-time) |
| `phase` | `start` 1 < `update` 2 < `end` 3 (`heartbeat` 4, compared only among heartbeats) |
| `seq` | [3.2](#32-other-identifiers) |
| `event_id` | the 16 bytes in RFC 9562 order (the order of the canonical string). ClickHouse compares `UUID` values by their 64-bit halves, which is not byte order, so the SQL compares `UUIDToNum(event_id)`; another engine must compare bytes. |


- **NULLs never overwrite** (tested). A JSON `null` in a request is the same
  as an absent key.
- **Explicit empty values do overwrite:** `tags: []`, `extra.metadata: {}`,
  `name: ""` are values (tested). Arrays and maps therefore carry a
  `*_set` flag instead of using emptiness as "absent". The one exception is
  a LangSmith patch whose whole `extra` is empty, which provides nothing
  ([langsmith-compat 4.2](langsmith-compat.md#42-the-run-operation-wire-fields)).
- **Objects and arrays are whole values.** `extra`, `outputs`, `tags`,
  `events` and the `metadata` map are replaced, never deep-merged: a client
  that changes one resends it whole, as `RunTree` does and as the SDKs' own
  post-and-patch combining assumes. The `metadata` map and `extra` come from
  the same event field and so always agree: an `extra` without a `metadata`
  key provides an empty map.
- **A payload and its blob pointer move together:** `inputs` and
  `inputs_ref` are chosen by the same condition (`inputs` provided), so a
  later inline value also clears an older pointer (tested).
- **Heartbeat snapshots are provisional:** a heartbeat's value for a field
  shows only while no `start`, `update` or `end` provides that field; among
  heartbeats the latest wins. A snapshot sent after the end (a timer racing
  the end) never replaces final outputs or usage (tested).
- **Ties:** equal `event_time` → the later phase wins (an `end` beats a
  `start`, whatever the seq; tested); then greater `seq` (per-process
  monotonic); equal `seq` too (two processes) → greater `event_id` in byte
  order wins (tested). A later `event_time` beats a greater `seq` (tested).
- **Commutative and idempotent:** any delivery order, any duplication, any
  replay of the same events preserves merged customer values, identity and
  event/receive-time extrema. `event_count` counts physical rows and may
  increase when replay appends duplicates. This holds before and after
  ClickHouse's background merges (tested over all 24 orders of 4 events,
  before and after `OPTIMIZE ... FINAL`).
- **One key, one content:** an `event_id` identifies immutable content, so
  two stored events with the same merge key are byte-identical. The merge
  cannot order two different contents under one key: ClickHouse's `argMax`
  picks either, and the pick can change after a background merge. Replay
  keeps this invariant ([8.4](#84-raw-event-archive)).

### 5.4 Consequences

- **Open runs are visible:** a run with only a start event is listed with
  status `pending` (tested).
- **End before start:** the end event's fields are visible at once (status
  `success`, `name` NULL until the start arrives); when the start arrives the
  run is complete. Fields both events set resolve by event time, and the end
  wins a tie (tested).
- **Update after end** applies normally: late token usage, metadata or
  outputs replace older values (tested). A second event that sets
  `end_time` is ordered by that `end_time` ([5.2](#52-event-time)): a
  correction to a later end time wins, one to an earlier end time loses to
  the stored end (tested). `end_time` can be changed but never removed, so a
  run cannot be reopened.
- **Errors:** an event that sets `error` makes the status `error`, also after
  a successful end (tested).
- **Duplicates:** a retried request is a new request (`request_id`, `seq`,
  `event_id`) with the same values: the state does not change, `event_count`
  grows (tested). A replayed archive record is byte-identical (same
  `event_id` and `seq`); it preserves merged values and time extrema, but
  increases `event_count` when appended again. `POST /runs` for a run with
  a start event already stored returns 409; batch endpoints drop duplicate
  creates and succeed ([langsmith-compat.md 2.4](langsmith-compat.md#24-status-codes-the-sdks-rely-on)).
  Correctness never depends on duplicate detection.
- **Out-of-order across requests and processes:** no buffering; children may
  precede parents, and the trace view shows them under a placeholder until
  the parent arrives (or forever, if its process crashed). A trace may
  therefore have no root for part or all of its life
  ([5.7](#57-traces-without-a-root)).

### 5.5 Derived fields

Computed at read time, never stored. `runs_merged` and `trace_runs` compute
every field below except `depth` with the same expressions (tested: both
views agree); `depth` needs the run's ancestors and is computed by the trace
API in `orrery-core` from the trace's runs.

| Field | Definition |
| --- | --- |
| `status` | `error` if `error` is set; else `success` if `end_time` is set; else `pending`. Later: `zombie` when the run has heartbeats, no `end_time`, and `now() - last_heartbeat_received_at` exceeds the project's `heartbeat_ttl_seconds`. |
| `is_root` | `parent_run_id IS NULL` |
| `latency_ms` | `end_time - start_time` in milliseconds (Float64), at least 0 (a JS `end_time` can precede its `start_time` by under a millisecond, [5.2](#52-event-time)), NULL while open |
| `has_start` | Any normalized start event was received, including an open OTLP span. A completed OTLP end-only span leaves it false. |
| `event_count` | number of events (including duplicates) |
| `first_event_time`, `last_event_time` | min / max `event_time` |
| `first_received_at`, `last_received_at` | min / max `received_at`; rule watermarks, live views and zombie sweeps select by `last_received_at` through `runs_changed_in` ([5.6](#56-implementation-in-clickhouse)), so clock skew cannot hide runs |
| `last_heartbeat_at` | max `event_time` of heartbeat events (the producer's time, for display), NULL without one |
| `last_heartbeat_received_at` | max `received_at` of heartbeat events, NULL without one. Zombie detection uses it, so a producer clock running behind cannot make a live run look dead, and one running ahead cannot hide a dead one (tested). |
| `depth` | depth in the rendered spanning forest, including placeholders; zero for a rendered root. On a consistent LangSmith chain this equals the stored dotted-order segment count minus one. |

When a read must choose one of a run ID's conflicting identities, prefer an
identity with a normalized start event, then greater `last_received_at`, then
the lexicographically smallest full identity `(workspace_id, project_id,
trace_id, run_id, start_time)`. UUID order is unsigned network-byte order and
time order is signed Unix microseconds. Candidate scope remains that of the
request: a trace hint limits candidates to that trace; a workspace run lookup
and initial feedback filing consider every identity in that workspace. Merge
fields within each immutable identity before applying this selector; never
combine usage from losing identities into the winner.

A trace renders a deterministic spanning forest. Resolve duplicate identities
before graph construction, then break each parent cycle at its smallest
`(start_time, run_id)` member (including a self-cycle). Preserve the stored
`parent_run_id`; `rendered_parent_run_id` and `depth` describe the displayed
forest. `cycle` marks cycle members, and `identity_conflict` marks a run for
which that trace had multiple candidate identities. These flags describe
instrumentation anomalies, not changes to archived events. Stored LangSmith
`dotted_order` is retained; OTLP ordering derives from the rendered forest.
Usage follows the selected identities and existing bounded stored-ancestry
rollup rule (§9); repairing a display edge does not rewrite billing evidence.
See [ADR 0025](../adr/0025-run-identity-and-trace-forest.md).

### 5.6 Implementation in ClickHouse

- `run_events` (`MergeTree`, sort key `(workspace_id, trace_id, run_id,
  event_time, seq)`, partitioned by month of `start_time`): the append-only
  log. Trace loads and run detail read one contiguous key range.
- `runs` (`AggregatingMergeTree`, sort key `(workspace_id, project_id,
  start_time, run_id)`, same partitioning), fed by `runs_mv`: each field is an
  `argMaxIf(field, merge_key, <provided>)` state ([5.3](#53-the-rule)); event
  bookkeeping uses `min`/`max`/`sum` simple aggregates. Payloads are kept only
  as previews (the first 2,048 Unicode scalar values) to keep list queries narrow.
  `has_error`, `has_end` and `has_parent` (`max` of a per-row flag, migration
  0007) record whether any event provided `error`, `end_time` or
  `parent_run_id`; since nulls never overwrite values this is exactly
  whether the merged field is set, so `runs_merged` derives `status` and
  `is_root` from them without merging those states (tested against
  `trace_runs` and the reference merge, and across the upgrade from
  migration 6). Their DEFAULT expressions fill inserted rows and older
  parts from the row's own states.
- Reads always finalize with `argMaxIfMerge(...) ... GROUP BY` the run key
  (merge on read): `runs_merged(workspace_id = …)` for lists, filters and
  stats, `trace_runs(workspace_id = …, trace_id = …)` for traces and run
  detail, and `traces_runs(workspace_id = …, trace_ids = [...])`, the same
  merge for a set of traces (one key range per trace), for the full state of
  a page of runs and the trees of several traces at once. Predicates on `project_id`, `start_time` and `run_id` are pushed
  into the primary key, and `run_id` / `trace_id` predicates into bloom-filter
  skip indexes on `runs`, so an id lookup without the sort-key prefix reads a
  granule or two instead of the whole workspace (tested); predicates on
  merged fields apply after the merge.
- **Changed since:** `runs_changed(workspace_id, project_id, since)` returns
  the merged runs of a project that received an event after `since`. It
  first selects the keys of rows with `last_received_at > since` from the raw
  `runs` table, pruned by a minmax skip index, then merges only those runs
  through the primary key, so the cost follows the number of changed runs,
  not the project's history (tested with 100,000 runs).
  `runs_changed_in(workspace_id, project_ids, since)` (migration 0010) does
  the same for up to 1,000 projects at once, which the changed-runs read
  of the `Storage` trait uses (a dataset rule scans every experiment of its
  dataset in one read; tested to find what `runs_changed` finds). A start-time bound
  would miss runs that started long ago and ended just now, which is the
  long-running worker case.
- **Caveat:** ClickHouse's `argMax` skips rows whose *argument* is NULL. For
  a field whose condition is its own presence this is harmless; a companion
  column (the `*_ref` pointers) is therefore coalesced to `''` inside the
  aggregate and turned back into NULL after it.
- Engine independence: these semantics are defined here and in
  `orrery-core`; another engine must pass the same conformance tests.

### 5.7 Traces without a root

A trace is **rootless** when none of its selected runs has `is_root`, over the
whole trace in the workspace (every project, every start time). This is
ordinary. An OTLP exporter sends a span when it ends, so a trace is rootless
from its first delivered child until its root is delivered. It stays rootless
if the root is never delivered: the process died, the exporter lost the span,
or the parent runs in a process that does not export here.

Orrery never invents a root. `parent_run_id`, `is_root`, stored events and the
archive do not change, and no synthetic run or event is written. Every run read
returns the same values for a run whether or not its trace has a root, except
the read-time `parent_missing` marker of a `root_only` listing
([below](#runs-whose-parent-never-arrived)).

Each trace has one **head**. With a root, it is the first root in sibling order
([6](#6-dotted_order)). Without one, it is the first run in sibling order whose
parent is not stored, or the trace's first run when every parent is stored (a
cycle). A placeholder is never a head. A head locates and names a trace. Unless
it is a root, it is not the trace's input, output or outcome.

`POST /api/v1/traces/query` returns one `TraceSummary` per trace, under its
head's project and `start_time`:

- `status`, `end_time`, `latency_ms`, `inputs_preview` and `outputs_preview` are
  the head's when it is a root, and null for a rootless trace. Null means
  unknown: a rootless trace never reads as `success`.
- `run_count`, `error_run_count`, `first_token_time`, `last_received_at`,
  `total_tokens` and `total_cost` cover every selected run of the trace, with
  the totals a root returns
  ([langsmith-compat.md 9.1](langsmith-compat.md#91-token-and-cost-rollups)).
- `filter` and `search` match a trace when any of its runs in the query's
  projects and time range matches.

`root_state` is `present` when the trace has a root; else `awaiting` while the
greatest `last_received_at` over the whole trace is less than 1 hour old; else
`absent`. Server receive time decides, and a capped tree is never the source. A
later event returns `absent` to `awaiting`, and a root makes it `present`.
`absent` says only that no root has arrived. It does not say that an agent
stopped or failed, and it changes no run's `status`.

`remote_parent` is true when the trace has no root and every run whose parent
is not stored carries OTLP `flags` with both 0x100 and 0x200: each such parent
runs in another process. False does not prove a parent is local, since a
producer may omit the flags.

A root's arrival can change a trace's head, and with it the trace's project,
start time, stats bucket and position in a page. Lists and counts must not
assume otherwise.

Project stats keep `run_count`, `error_count`, `error_rate` and the quantiles as
they are. A rootless trace is never counted there under `root_only`.
`rootless_trace_count` counts rootless traces by their head, and
`rootless_error_trace_count` counts those holding an error run.

#### Runs whose parent never arrived

A run whose parent is not stored, in a trace that has no root, is listed as a
root once its trace has **settled**: no run of the trace, in any project, was
received for the settle window (the rule settle horizon, 2 minutes,
`SETTLE_HORIZON`; a trace is settled when its greatest `last_received_at` is at
or before `now - window`). [ADR 0041](../adr/0041-runs-whose-parent-never-arrived.md)
decides it, on top of the provisional placeholders of [6](#6-dotted_order):

- `root_only` run queries (`POST /api/v1/runs/query`) list it beside the roots,
  with `parent_missing: true`. `is_root` stays false, the stored events do not
  change, and nothing is written: the listing is derived at read time. Every
  run of such a trace whose parent is not stored is listed; a run under one of
  them is not. Its usage is its own subtree's, never its trace's totals.
- A rule with the default filter reaches it: the scan pass that stays the
  settle horizon behind adds the ended runs of the settled rootless traces
  whose last event its cursor passed. Its job's input is the run's own.
- A thread already has the trace's head as a turn ([7](#7-threads)).
- When the parent arrives the trace has a root again, the run is a child, and
  normal last-writer-wins applies: the next listing shows the parent, not the
  run. A job a rule enqueued meanwhile stays.

`parent_missing` is a read fact, not a status: it does not say that an agent
died. A live trace whose root is still open and that sends nothing for the
window reads the same until it sends again or its root arrives.

Unchanged: the `is_root` filter, experiment root runs
([11](#11-datasets-examples-and-experiments)), project stats (a rootless trace
is counted by `rootless_trace_count`, never in `run_count`), and every
LangSmith-compatible read. A rule's default filter stays `is_root = true` for
the runs it reads; the settled runs above are added to it. An explicit rule
filter reaches any ended run, as before.

## 6. `dotted_order`

- LangSmith runs: stored as sent after validation
  ([langsmith-compat.md 4.3](langsmith-compat.md#43-dotted_order-and-trace_id)).
  Segment format `%Y%m%dT%H%M%S%fZ<run uuid>`, joined by `.`; lexicographic
  order is execution order within a trace.
- OTLP runs: `dotted_order` is NULL in storage (a span does not know its
  ancestors' start times, and children may arrive first). The trace API and
  the LangSmith-compatible reads derive it at read time by walking the parent
  chain within the trace, building each segment from the run's `start_time`
  and `run_id`. A run whose parent is missing starts a new chain under a
  placeholder. A missing OTLP parent uses its earliest known direct child's
  start solely for provisional ordering; ties choose the smallest project UUID.
  The node is explicitly `placeholder: true`, with no observed end, latency,
  tokens or cost. More children or the real parent may change derived dotted
  order/depth. These synthetic times are never persisted as events or included
  in latency/billing observations. The real parent replaces the placeholder.
  LangSmith-compatible reads never return it, `name` or
  `run_type` as `null` ([langsmith-compat.md 9](langsmith-compat.md#9-reading-runs-p1)).
- A missing ancestor that a stored `dotted_order` names is a placeholder with
  that segment's start. Stored orders that disagree on it choose the smallest
  `(start_time, project UUID, parent run id)`, so every read renders the same
  forest; a run that did arrive is never changed by them.
- Run order everywhere: `(start_time, run_id)`, for the siblings of a trace
  and for every tie of a read that orders runs. `run_id` compares as its 16
  bytes in RFC 9562 order, the order of the canonical string and of `RunId`.
  ClickHouse compares a `UUID` by its 64-bit halves, the second half first,
  so its SQL compares `UUIDToNum(run_id)` wherever an order is decided
  (`ORDER BY`, a tuple comparison, `argMin`); another engine must compare
  bytes. Runs that tie are real: an agent's model call and the tool it asked
  for can start in one microsecond.
- That order decides the runs queries and their pages under every sort, the
  trace tree and which runs a capped trace keeps (and, by trace id, which
  traces a capped lookup of several keeps), a thread's turns and which are its
  first and last, the runs of a comparison and which of them its cap keeps,
  which runs the subtree rollups of a huge trace read, and the ties of
  changed runs after their receive time (tested in
  `crates/orrery-storage/tests/run_order.rs`).
- A cursor is a place in one order, so a walk ends in the order it began in.
  Cursors of the kinds `runs1` and `turns1` were issued in ClickHouse's own
  order, and are honored in it to the end of their walk: a backfill keeps its
  cursor in Postgres across a restart. New walks use `runs2` and `turns2`. A
  rule's cursors hold no kind, and Postgres cannot tell which of them stopped
  in a ClickHouse tie: migration 0037 moved every rule cursor that names a run
  to the nil id. A cursor in a tie scans that tie again, one whose receive and
  start time no other run shares scans only its own run again, and job
  idempotency keys keep either from enqueuing a run twice (tested).
- Every cursor is versioned ([ADR 0038](../adr/0038-migrate-then-roll-and-versioned-page-cursors.md)):
  its kind is letters naming the list and digits its version (`runs2`,
  `turns2`, `threads1`, `traces1`, `fb1`, `cmp1`; `m1` and `d1` inside the
  base64url of metadata cursors). A server reads the versions it knows and
  answers a cursor of the same list with a higher version 400
  `cursor_version_unsupported`, so a client restarts from the first page;
  cursors are never portable to an older API (tested:
  `crates/orrery-api/tests/cursor_versions.rs`).

## 7. Threads

`last_end_time` is the maximum known end among the root turns selected by the
query's project, thread and half-open start-time range. It is null only when
none of those turns has an end. An older turn may end after a newer one; a
newest open turn does not erase known history. This field never declares the
thread complete; future thread liveness requires a separate field. Thread
detail summarizes all turns; pagination of the turns does not clip its summary.

- A **thread** is the set of **turns** of one project that share a
  `thread_id`. A turn is a root run, or the head of a rootless trace. A
  rootless trace's thread id is that of its first run, in sibling order, that
  has one, and its turn belongs to its head's project. A child run of a trace
  with a root never forms a turn. No separate table: the threads view groups
  `runs_merged` rows.
- `turn_count`, `first_start_time`, `last_start_time`, `total_tokens` and
  `total_cost` cover every turn; a rootless turn adds its whole trace's totals.
  `rootless_turn_count` counts rootless turns. `error_count`, `last_end_time`,
  `first_inputs_preview` and `last_outputs_preview` cover root turns only;
  `rootless_error_turn_count` counts rootless turns holding an error run. A
  turn can appear or vanish when a root lands, if the producer sets the thread
  id on only one side. Feedback on a head stays on that run, so it leaves the
  thread's turn feedback when a root takes over.
- `thread_id` is derived per event from the first present of:
  - LangSmith `extra.metadata.thread_id`, `extra.metadata.session_id`,
    `extra.metadata.conversation_id` (LangSmith's thread keys; the SDK
    copies a parent's metadata to its children);
  - OTLP `session.id` (OpenInference and Langfuse), `gen_ai.conversation.id`,
    `langfuse.session.id`, the same three keys under `langsmith.metadata.*`,
    then the three LangSmith keys of the span's assembled metadata
    ([4.1](#41-fields): Langfuse, OpenInference and Traceloop metadata).
- Values are strings (numbers in decimal); empty strings, other JSON types
  and values longer than 1 KiB are not thread ids, so the next key is tried.
  The merged `thread_id` follows the merge rule; it is not cleared by a later
  event without one.
- The metadata key `session_id` is unrelated to the LangSmith operation field
  `session_id` (the project).

## 8. Payloads, offload and archive

### 8.1 Offload rule

- Applies at ingest to each payload field of each event (`inputs`,
  `outputs`, `error`, `events`, `extra`, `serialized`) and to example
  `inputs`/`outputs`.
- Size is measured on the canonical JSON text ([4.1](#41-fields)).
  An error payload is measured and stored as a canonical JSON string, including
  its quotes and escapes. Full-value API reads decode it once (the SDK receives
  a string); previews may be truncated JSON text, not a complete JSON value.
  **≤ 64 KiB (65,536 bytes): inline**, stored in full, `*_ref` NULL.
  **> 64 KiB: offloaded**: the full canonical JSON is written to the blob
  store zstd-compressed, the column holds a **preview** (the first 8 KiB,
  cut on a UTF-8 character boundary; not valid JSON in general) and `*_ref`
  holds the pointer.
- Attachments always go to the blob store.

### 8.2 Pointer format

```
orrery-blob:v1:<size_bytes>:<blake3_hex>:<key>
```

`size_bytes` is the uncompressed canonical size, `blake3_hex` the 64-hex
BLAKE3 of the uncompressed bytes (recorded from day one for later
content-addressed storage), `key` the blob key (may contain `/`; never `:`).
Readers must reject other prefixes or versions.

A blob whose bytes fail their integrity check (an offloaded payload whose
size, zstd stream or BLAKE3 hash differs from its pointer; an attachment
whose stored size or hash differs from its `run_attachments` or example
row; an archive segment that does not decode) is never served as data and
never answers 500. Reads through either API answer 502 with the stable code
`blob_corrupt` (LangSmith's surface: 502 with a `detail`; OTLP: 502, gRPC
`DATA_LOSS`), without `Retry-After`, since a retry reads the same bytes. An
attachment of the recorded size streams with its last chunk held back until
the hash is known, and ends in an error instead of it when the hash differs
(the 200 was sent before its bytes were read). Each such failure is logged
with the blob key and the check that failed, never the bytes. Archive
segments are read only by replay, which counts a segment that does not
decode under `failed.corrupt_segment` of its report, logs its key and
replays the other segments (tested: `crates/orrery-ingest/tests/replay_modes.rs`, `crates/orrery-api/tests/blob_corrupt.rs`,
`crates/orrery-blob/src/attachment.rs`).

### 8.3 Blob key layout

Dates are UTC; `{yyyy}/{mm}/{dd}` of a run is that of its identity
`start_time`, so a run's blobs share its ClickHouse partition month.
`{upload_id}` is a fresh UUIDv7 of an example write request: its blobs are
written before the request commits and is given its dataset version, so
they cannot be keyed by the version; a request that fails deletes what it
uploaded (best effort). What a crash leaves behind (an example upload that
never committed, a run attachment whose event never reached the trace
store) is deleted by the orphaned-blob sweep of the `worker` and `all`
roles: every hour, run attachments and example blobs written more than
24 hours ago that no `run_attachments` row (in any version) or example
revision points to (tested). A deleted run attachment whose request
reached the raw archive is written again by a replay, which decodes the
archived body; the orphaned-blob sweep never touches run payload blobs or the
archive.

| Kind | Key |
| --- | --- |
| Run payload field | `payloads/{workspace_id}/{yyyy}/{mm}/{dd}/{run_id}/{event_id}/{field}.json.zst` |
| Run attachment | `attachments/{workspace_id}/{yyyy}/{mm}/{dd}/{run_id}/{event_id}/{part_index}` (name, content type, size and hash in `run_attachments`) |
| Example payload field | `examples/{workspace_id}/{dataset_id}/{example_id}/{upload_id}/{field}.json.zst` |
| Example attachment | `examples/{workspace_id}/{dataset_id}/{example_id}/{upload_id}/attachments/{part_index}` (also a run attachment copied to the example, inside the store) |
| Raw request archive | `archive/v1/{workspace_id}/{yyyy}/{mm}/{dd}/{hh}/{node}-{segment_uuid}.seg.zst` (receive time; `{node}` is the writing process's node id, `[a-z0-9-]{1,63}`, and `{segment_uuid}` a fresh UUIDv7, so keys sort by hour, then node, then time) |
| Replay payload field | `replays/{replay_id}/payloads/{workspace_id}/{yyyy}/{mm}/{dd}/{run_id}/{event_id}/{field}.json.zst` (a replay into fresh tables writes its offloaded payloads here, never over a key the live tables point to) |
| Tombstone | `tombstones/v1/{workspace_id}/{kind}-{uuid}.json` ([8.4](#84-raw-event-archive)) |
| Erasure marker | `erasures/v1/{workspace_id}.json` (`{"workspace_id", "erased_at"}`, outside the workspace's prefixes) |
| Readiness probe | `health/probe`: one small object, not tenant data, that `/readyz` reads (and writes when it is missing) to check the store; `health/write-probe`, which `/readyz` of the roles that acknowledge writes (`all`, `ingest`) overwrites at most every three seconds to check that the store takes a write (tested: `crates/orrery-api/tests/readiness_writes.rs`) |

### 8.4 Raw event archive

Every accepted ingest request, and **every other write that reaches
ClickHouse** (feedback created, updated or deleted through either API,
annotation-queue submissions, feedback written by evaluator jobs, run and
project deletions (as tombstones outside the archive, below)), is
archived **before** it is acknowledged
([ADR 0006](../adr/0006-payload-offload-and-raw-event-archive.md)), so that
replay can rebuild ClickHouse completely: human labels survive, and deleted
feedback, runs and projects stay deleted. The archive and ClickHouse are
written at once, so a failed archive write can leave a stored row for the
client's retry to archive. A record the archive can never take, for an
envelope over its limit or more than its buffer holds, cannot be retried into
it: such a request is refused with 413 before either is written. A segment
holds the records of
one workspace and one receive hour from one group commit; it is one zstd
frame with a content checksum, written once and changed only by the scrub
([4.4](#44-personal-data)). A record is
a big-endian u32 envelope length, the envelope as JSON (at most 64 KiB), a
big-endian u64 body length and the body bytes exactly as received (still
compressed if they arrived compressed). Envelope (`content_type`,
`content_encoding` and `project_hint` are left out when the request had
none):

```json
{
  "v": 1,
  "request_id": "<uuid>",
  "received_at": "<RFC 3339, microseconds>",
  "workspace_id": "<uuid>",
  "protocol": "langsmith-multipart | langsmith-batch | langsmith-run | langsmith-patch | otlp-http-protobuf | otlp-http-json | otlp-grpc | langsmith-feedback | langsmith-feedback-update | langsmith-feedback-delete | orrery-feedback",
  "path": "/langsmith/runs/multipart",
  "content_type": "multipart/form-data; boundary=…",
  "content_encoding": "zstd",
  "project_hint": "<Langsmith-Project header, if any>",
  "seq_base": 1798000000000000,
  "seq_count": 42,
  "mapping_rules": 1,
  "rejected_feedback": "<base64url bitmap>",
  "redacted_keys": ["user.email"],
  "scrubbed_ops": "<base64url bitmap>",
  "scrubbed": true
}
```

| Protocol | Body |
| --- | --- |
| `langsmith-*`, `otlp-http-*` | the request body exactly as received |
| `otlp-grpc` | the `ExportTraceServiceRequest` message as received, without its 5-byte gRPC frame header; when the frame was compressed, still compressed, with the `grpc-encoding` as `content_encoding` (`content_type` is `application/grpc`) |
| `langsmith-feedback-update`, `langsmith-feedback-delete` | the `PATCH` body as received (empty for a delete); the feedback id is in `path` |
| `orrery-feedback` | the normalized write as JSON: `{"op": "create" \| "update" \| "delete", "feedback": <the complete row written, including id and version>}`, from orrery's API, annotation-queue submissions and evaluator jobs |

Credentials (`x-api-key`, `Authorization`, cookies) are never archived.
Replay feeds records through the same decoding with `request_id` and `seq`
from the envelope, so it reproduces each event's `event_id` and `seq`. A
LangSmith request's `seq` block counts its operations and then its
feedback entries: a feedback entry's `version` is its block value and its
write time (`created_at` of a new entry) the request's `received_at`, so
replay rewrites the same feedback rows.
`rejected_feedback` (left out when empty) is a bitmap, base64url without
padding, of the positions among the request's decoded feedback entries
(bit `i % 8` of byte `i / 8` for position `i`) that ingest refused for a
reason the body alone does not tell: the key's feedback config at
receive time, or a project that did not exist
([section 10](#10-feedback)). Replay refuses the same entries, whatever
the configs are by then; the refused entries keep their `seq` values, so
the others get the same versions.
`redacted_keys` (left out when empty) lists, sorted, the attribute keys removed
from the request before mapping ([4.4](#44-personal-data)). `scrubbed_ops`
(a bitmap like `rejected_feedback`, left out when empty) names the operation
positions the scrub removed, which a replay skips; a rewritten body is stored
decoded, with `content_encoding` left out. `scrubbed` (optional, default false)
marks a record the scrub has finished with: its redacted values are gone (a
rewrite that only removed tombstoned spans leaves it false).
`feedback_materialized` (optional, default false) marks an original request
whose feedback is preserved in companion `orrery-feedback` records (§10).
Companions retain the complete resolved rows, including their original versions;
original request body bytes are never replaced. Acknowledgement requires both.

`mapping_rules` is the version of the rules of the record's protocol
family (LangSmith and OTLP each count their own versions from 1). Version 2
preserves payload number tokens; version 1 replay retains its original numeric
conversion and overflow rejection. LangSmith version 5 treats an empty
`extra` on a patch as not provided ([5.3](#53-the-rule)). Replay keeps each
record's version, so a run stored under LangSmith version 4 keeps what its `{}`
patch wiped; restoring it means replaying into fresh tables under version 5,
which needs a replay mode that does not exist yet. Only the scrub rewrites raw
archive bytes.
An OTLP
record's `seq` block counts the spans its body decoded to; spans rejected
while decoding (OTLP/JSON spans with a field of the wrong type) take no
`seq`, rejected decoded spans do. An export without spans is not archived.
A `POST /runs` answered 409 is archived too, before the answer (an archive
failure turns the 409 into a 503): the stored create may be an earlier
attempt of the same request whose archive write failed after ClickHouse
took it, and the SDK takes the 409 as success. Replay therefore drops a
second create of a run, as ingest does (batches archive their duplicate
creates as well).

**Tombstones.** Deletions are recorded outside the archive, as small objects
written to the blob store before the delete is acknowledged (ADR 0034):
`tombstones/v1/{workspace_id}/{kind}-{uuid}.json` holding
`{"kind": "project" | "traces" | "shred", "project_id", "trace_ids"?,
"deleted_at", "hours"?, "created_before"?}`. Their prefix is read before a
replay, and an older binary never lists it. The `orrery-delete` archive protocol
is reserved and never written.

**Deletes on replay.** Project deletions are read from the metadata store, which
replay requires, and trace deletions from the tombstones: replay drops the
operations and feedback of a tombstoned trace whatever the receive order, one
operation at a time, so the rest of a record keeps its positions (and `seq`),
and `orrery-feedback` rows of a tombstoned trace are skipped too. Replay refuses a record naming a deleted project, whether the
deletion came before or after its `received_at`, and drops every update of a run
whose create it refused. The record's segment does not matter (segments are per
workspace and hour, so they mix projects and cannot be dropped whole). Feedback
deletes replay as writes of the tombstone row (`is_deleted = 1`) with their
recorded version. Records of one receive hour replay node by node, so an update
can come before its run's create, and with a random node id one restart is
enough. An update of a run the replay does not know yet therefore waits, even
when it names a project. A replay resolves waiting updates by receive time,
never the wall clock: once it has passed the receive hour their 60 s window ends
in, it drops those of a refused run, writes those that named a project there,
joins the rest to a stored run, and writes what is left to `default` as of the
receive time. A create received after that point comes too late to refuse them:
this is the only limit on dropping a refused run's updates. An update without
`dotted_order` cannot wait, because only its run's create or a stored row gives
it an identity: one that replays before its create fails and stays in the archive
only (a known gap, stated by a test). A replay that omits runs differs from what
live wrote, so it goes to fresh tables (the replay rule below).

Replay only reads the metadata store: it never creates a project. A
`session_name` (or OTLP project name) resolves as of the record's
`received_at`, to the project not deleted by then that had that name then:
by its current name or by one a rename has since replaced, since each rename
keeps the name it replaced with the times it was given and taken away
(`project_names`, migration 0038; tested). An operation that named a project
renamed since therefore replays into that project, as live ingest wrote it,
even when another project took the name later. With no project having the
name then, it resolves to the earliest project that has had the name from
its creation on and was created after the record, since the record's own
request may have created it; a project that took the name by a rename after
the record is not one. An operation that named a project deleted since is
dropped like one naming its id, however the name was reused later, and so is
one whose name resolves to no project, counted in the `unknown_project` drops
and logged. Renames made before migration 0038 kept no history: such a
project resolves as if it had its current name from its creation. In a split
deployment, a run sent under the old name through another process before
that process heard of the rename (milliseconds, at most the 60 s cache
lifetime when a notification is missed: architecture, project resolution)
went to the renamed project live, and replays to the name's holder at its
receive time. Operations naming a project by id are unaffected.

**Replay rule.** Replay has two modes. Replaying **in place** (`--allow-existing`)
writes into tables that already hold the original events: because a replayed
event keeps its merge key ([5.3](#53-the-rule)), it must reproduce them byte
for byte, so each record uses its recorded `mapping_rules` version, the model
prices as of its `received_at` ([section 9](#9-tokens-and-cost)) and exactly its
`redacted_keys`. Replaying **into fresh tables** (the default) may change values
(a mapping fix, new rules, repricing, a tightened redaction policy: each record
also loses the workspace's current effective set), and its payloads go under
`replays/{replay_id}/`; the fresh tables replace the live ones once the replay
has caught up. Online cutover is not built: V1 stops ingest, replays and switches
the database (dual-writing new ingest is left for later). A replay never
appends changed events next to the originals. A fresh target counts only the
physical rows delivered to that target; replaying into an existing target may
increase `event_count` without changing merged values, identity or time extrema.
Create-conflict handling may suppress particular duplicate rows; replay correctness
does not require storage-level physical deduplication.

## 9. Tokens and cost

Pricing regex conformance uses the documented Rust `regex` dialect; an oracle's
restricted subset does not narrow accepted patterns. Independent cases must
report unsupported patterns as unsupported, never as a product failure or
passing coverage. [Pricing regex vectors](pricing-regex-vectors.json) separate
explicit syntax/Unicode matching cases from rejected constructs. Compiled-size
boundary checks are engine conformance, not an independent matching oracle.


- **Extraction (per event):**
  - LangSmith: `outputs.usage_metadata`, else `extra.metadata.usage_metadata`
    (`input_tokens` → `prompt_tokens`, `output_tokens` →
    `completion_tokens`, `total_tokens`, `input_cost` → `prompt_cost`,
    `output_cost` → `completion_cost`, `total_cost`), else
    `outputs.llm_output.token_usage` (`prompt_tokens`, `completion_tokens`,
    `total_tokens`). Details (`input_token_details`, `output_token_details`,
    `*_cost_details`) go to `usage_details`.
  - OTLP (`orrery_core::usage::usage_from_otel`; each count takes the
    first attribute that holds a non-negative integer, or a float without
    fraction, as JavaScript exporters send):
    - input: `gen_ai.usage.input_tokens`, deprecated
      `gen_ai.usage.prompt_tokens`, `llm.token_count.prompt`
      (OpenInference), `ai.usage.tokens` on an embedding of [4.2](#42-run-types)
      rule 6; output: `gen_ai.usage.output_tokens`,
      `gen_ai.usage.completion_tokens`, `llm.token_count.completion`;
      total: `gen_ai.usage.total_tokens` (Traceloop, the LangSmith
      exporter), `llm.usage.total_tokens` (Traceloop's older
      instrumentations), `llm.token_count.total`;
    - else Langfuse's `langfuse.observation.usage_details` (a JSON object
      as text: `input` / `output` / `total`, or the OpenAI usage object its
      OpenAI wrapper sends: `prompt_tokens`, `completion_tokens`,
      `total_tokens`, `prompt_tokens_details`,
      `completion_tokens_details`);
    - costs from `llm.cost.prompt` / `completion` / `total`
      (OpenInference), else `langfuse.observation.cost_details` (`input`,
      `output`, `total`);
    - details: cache reads (`gen_ai.usage.cache_read.input_tokens`,
      Traceloop's `gen_ai.usage.cache_read_input_tokens`,
      `llm.token_count.prompt_details.cache_read`), cache writes
      (`gen_ai.usage.cache_write.input_tokens`, its earlier name
      `gen_ai.usage.cache_creation.input_tokens`,
      `gen_ai.usage.cache_creation_input_tokens`,
      `llm.token_count.prompt_details.cache_write`), audio
      (`gen_ai.usage.audio.input_tokens` / `output_tokens`,
      `llm.token_count.*_details.audio`) and reasoning
      (`gen_ai.usage.reasoning.output_tokens`, Traceloop's
      `gen_ai.usage.reasoning_tokens` and `llm.usage.reasoning_tokens`,
      `llm.token_count.completion_details.reasoning`).
    - Producer profiles (mapping rules 7 on), on a span that matches a row of
      [4.2](#42-run-types) rule 7, whichever rule typed it. Each fills a count
      only where the attributes above, Langfuse's objects included, give none:
      - Claude Code: input is the checked sum of `input_tokens`,
        `cache_read_tokens` and `cache_creation_tokens`, because its
        `input_tokens` leaves out cached tokens while `prompt_tokens` and the
        pricing budget include them. All three must hold a valid count: this
        producer sends a cache count of 0 as 0, so an absent part is unknown.
        Otherwise, and on overflow, input stays absent and the valid counts
        remain. Output is `output_tokens`; the `cache_read` and
        `cache_creation` details are `cache_read_tokens` and
        `cache_creation_tokens`.
      - Codex: the `reasoning` detail is `codex.usage.reasoning_output_tokens`.
        Its span names no model, so it is not priced, and its duration is its
        stream handler's, not the model call's.
      - `codex.turn.token_usage.*` repeats a turn's calls on
        `session_task.turn` and is never read.
    - `usage_details` holds the result in the shape of LangSmith's
      `usage_metadata` (`input_tokens`, `output_tokens`, `total_tokens`,
      `input_token_details` with `cache_read`, `cache_creation`, `audio`,
      `output_token_details` with `reasoning`, `audio`, and `input_cost`,
      `output_cost`, `total_cost`), so runs of both protocols carry the same
      fields. From mapping version 6 a reported cost in `usage_details` is the
      source number: the attribute's stored number, or the token of Langfuse's
      JSON text, which is parsed as a payload. A cost the rules refuse stays
      out of `usage_details` and remains in `attributes`. A `total_cost`
      derived from its parts is the typed sum. Versions 1 to 5 replay with
      costs rounded to 1e-9 USD and Langfuse text parsed as before; a
      current-policy remapping requires a fresh target
      ([8.4](#84-raw-event-archive)).
  - Counts in both protocols, including priced detail counts, accept finite
    mathematical integers in `[0, 2^64-1]`: `3`, `3.0` and `3e0` mean the same
    count. Conversion uses exact decimal arithmetic, without rounding a fraction
    or coercing a string. Signed zero is zero. Negative, fractional, nonfinite
    and out-of-range counts are dropped.
  - `total_tokens` missing but both parts present: their checked sum. On overflow
    the derived total stays absent and the valid parts remain; a valid producer
    total is retained even when it differs from or cannot be derived from parts.
  - Mapping version 3 adopts this count policy. Replay of versions 1 and 2 keeps
    their original lexical-integer LangSmith counts, OTLP integral-float limit
    of 2^53, and lexical-integer priced details. New numeric payload spelling
    remains lossless as introduced in version 2. A current-policy remapping of
    old records requires a fresh target under §8.4.
- **Cost:** a cost reported by the producer (any of `prompt_cost`,
  `completion_cost`, `total_cost`) is kept in `usage_details` and stored in the
  Decimal columns as the binary64 product of its value and 10^9, rounded half
  away from zero (`884.1079958715` stores `884.107995872`, though its exact
  binary value lies just below that half), and nothing is computed for that
  event. A reported cost below 5e-10
  USD reads 0 there: a known amount, unlike an unknown cost, which stays NULL.
  Otherwise ingest computes the costs of an event
  that itself provides `run_type` `llm` or `embedding`, a `model` and
  `prompt_tokens` or `completion_tokens`, from the model prices
  (`model_prices`, [section 12](#12-postgres-schema)). LangSmith computes
  costs for `llm` runs only; orrery prices `embedding` runs too, since
  they count toward totals.
  - **Candidate rows:** the event's workspace's rows and the global rows
    (`workspace_id` NULL) that were created at or before the event's
    `received_at` (rows are only ever added), whose `valid_from` is at or
    before the run's `start_time`, whose `provider` is NULL or equals the
    event's provider ignoring ASCII case (an event without a provider
    matches only NULL), and whose `model_pattern` matches the model: a
    regular expression in the syntax of Rust's `regex` crate (RE2-like: no
    look-around or backreferences, linear-time matching), searched anywhere
    in the name, so `^…$` anchors it. A pattern may take at most 128 KiB
    compiled (literal names take a few KiB, `^\w+-\d+$` 64 KiB; Unicode
    classes repeated many times exceed it), since every ingest process
    holds every row.
  - **Choice:** any workspace row wins over every global row; then the
    highest `priority`, the newest `valid_from`, the newest `created_at`,
    the greatest id.
  - **Computation** (LangSmith's greedy rule): visit priced detail keys in
    ascending Unicode scalar order, independent of JSON object order. Overlapping
    counts consume the remaining budget in that order, rather than adding tokens.
    For each token type the
    row's `input_price_details` prices (`cache_read`, `cache_creation`,
    `audio`, …) and the event's `usage_details.input_token_details` counts,
    that count (at most the tokens still unpriced) at that price, then the
    remaining `prompt_tokens` at `input_usd_per_million`;
    `completion_tokens` likewise with `output_token_details` and
    `output_price_details` (`reasoning`, …). Prices are USD per million
    tokens; round each detail amount and the residual separately to the nearest
    1e-9 USD (half up), then sum the rounded components. A zero-price detail still
    consumes its token count before later details or the residual. `prompt_cost` is set when `prompt_tokens` is known,
    `completion_cost` when `completion_tokens` is, and `total_cost` is the
    sum of the parts set; with only `total_tokens` known nothing is
    computed. Prices that change above a prompt size (tiers) are not
    modeled: the row's price applies to every token. A cache write is priced
    at the row's one `cache_creation` price, whatever its lifetime: neither the
    row nor a span without the split tells a five-minute write from a one-hour
    one, and Anthropic charges them 1.25 and 2 times input, so such a cost can
    read low. A workspace row can set another price.
  - Without a matching row the costs stay NULL: unknown, never 0. The
    event that provides the token counts must also provide the model and
    run type: both SDKs repeat `run_type` and a non-empty `extra` (with
    `ls_model_name`, `ls_provider`) in their end patch, and an OTLP span
    is one event; a run whose usage arrives in an event without them is
    not priced.
  - Ingest keeps every row in memory, so pricing costs no Postgres round
    trip: a process loads the table at startup (failing to start without
    it), reloads it at once when it adds a row itself, and checks every
    30 s whether the table changed (row count and newest `created_at`),
    so a row added through another process applies there within about
    30 s; events received meanwhile are priced without it. A reload reads
    the rows created since ten minutes before the newest one it holds and
    compiles only the new ones (all rows when it then holds fewer than
    the table), on the blocking pool.
  - Price changes never rewrite stored costs; a repricing replay into
    fresh tables does ([8.4](#84-raw-event-archive)).
- **Default prices:** global rows of `source` `seed` (migration
  `0007_default_model_prices.sql`: the current models of Anthropic,
  OpenAI and Google, at the vendors' prices as listed by OpenRouter's
  public models API on 2026-10-28), and of `source` `openrouter`, which
  `orrery admin sync-prices` imports from that API: one row per model,
  `provider` NULL, the pattern matching the model's OpenRouter id and its
  dated canonical name, `prompt` and `completion` as the input and output
  prices, `input_cache_read` / `input_cache_write` as `cache_read` /
  `cache_creation`, `internal_reasoning` as `reasoning`. A model whose
  price changed since the last import gets a new row valid from the
  import; an unchanged one gets none. Imported rows win ties with seed
  rows by being newer. No price table of another project (LiteLLM or
  others) is copied.
- **Aggregation:** token and cost totals of traces, threads, projects,
  experiments and stats sum **only runs with `run_type` `llm` or
  `embedding`**. Parent runs often repeat their child's usage (observed: a
  chain returning its LLM's output carries the same `usage_metadata`), so
  summing every run would double count. A token sum past 2^64-1 saturates
  at that value in every aggregate, like a rollup, and never wraps.
- **Rollups:** run reads return in `prompt_tokens`, `completion_tokens`,
  `total_tokens`, `prompt_cost`, `completion_cost` and `total_cost` the sums
  over the model runs of the run's subtree (a root run: of its whole
  trace), as LangSmith does, also in filters and sorts
  ([langsmith-compat.md 9.1](langsmith-compat.md#91-token-and-cost-rollups)).
  The stored event fields stay each run's own values, and a run's own
  reported usage reads back in `usage_details`.

## 10. Feedback

Stored in ClickHouse `feedback_v2` (`ReplacingMergeTree(version,
is_deleted)`, sort key `(workspace_id, project_id, run_start_time, run_id,
id)`, partitioned by the month of `run_start_time`; migration 0008, which
replaced 0004's `feedback` table sorted by run id).

**Filing.** A row is filed (sorted) like the run it is about, so the
feedback of a project's runs in a start-time range is one range of the
primary key, aligned with `runs`:

- run feedback: under the run's project and identity start time when the
  run is stored at the first write of the id; else under the project and
  start time the client names (LangSmith's `session_id` and
  `start_time`); else **unfiled**: the nil UUID as project and the Unix
  epoch as start time (or the named project at the epoch when only a
  project is named);
- thread and project feedback: under the project, at the epoch.

Initial run-feedback filing uses the same deterministic identity selector as
run detail (§5.5) at the first successful write. Without a stored identity,
validated hints apply, then unfiled defaults. Later identities never refile an
existing feedback ID. Its target, run/trace/thread identity, filing and
`created_at` remain immutable across updates, tombstones and recreation;
recreating a deleted ID replaces its content and makes it visible again.
Tombstones retain this identity until the trace is deleted or the workspace erased. See
[ADR 0025](../adr/0025-run-identity-and-trace-forest.md).

The filing of an id never changes (it is the sort key): rewrites keep it.
Reads of a project's feedback (its stats, experiment aggregates, run
filters) look at the filed range (a day around the runs' start times,
since a client's start time may differ slightly from the identity's) and
at the unfiled feedback, whose runs are looked up in `runs`; reads of a
run's feedback (its `feedback_stats`, comparison rows) and reads by run
id, trace id or feedback id use skip indexes and match whatever the
filing. Unfiled feedback is rare: the SDKs name the project and
start time of the runs they score, and the runs of feedback written later
are usually stored. Feedback filed under a project the client named
wrongly is found by run id and trace id (and counts in its run's
`feedback_stats`), not by that run's project or time range: it counts in
the stats of the project it names, not in those of the run's project or
experiment (as in LangSmith, which locates runs by the same fields).

| Field | Type | Source |
| --- | --- | --- |
| `id` | UUID | Client id (LangSmith) or [3.2](#32-other-identifiers) for jobs. |
| `target` | `run` \| `thread` \| `project` | `run_id` set → run; `thread_id` set → thread; else project-level (requires `project_id`). |
| `run_id` | UUID (nil UUID when not a run) | LangSmith `run_id` (defaults to `trace_id`). |
| `trace_id` | nullable | LangSmith `trace_id`. |
| `run_start_time` | DateTime64(6) | Filing (above): the run's identity start time if stored, else LangSmith `start_time`, else the Unix epoch. |
| `project_id` | UUID | Filing (above): the run's project if stored, else LangSmith `session_id`, else the nil UUID, resolved through the run at read time (feedback may arrive before its run). |
| `thread_id` | nullable | thread feedback (annotation queues). |
| `key` | string | metric name |
| `score`, `score_is_bool` | `Nullable(Float64)`, `UInt8` | numbers as is; booleans as 1/0 with `score_is_bool = 1` (returned as booleans) |
| `value`, `correction`, `extra`, `feedback_config`, `source_metadata` | JSON text | as sent |
| `comment` | string | |
| `source_type` | `api` \| `model` \| `app` | `feedback_source.type`; `app` = human feedback from orrery's UI and annotation queues |
| `source_user_id`, `source_user_name` | nullable | `feedback_source.user_*`; the reviewer for queue feedback |
| `source_run_id` | nullable UUID | `feedback_source.metadata.__run.run_id`: the evaluator run that produced it |
| `comparative_experiment_id`, `feedback_group_id` | nullable UUID | pairwise experiments |
| `is_error` | UInt8 | LangSmith `error` flag or `extra.error` |
| `created_at`, `modified_at` | DateTime64(6) | server times of the first and the latest write |
| `version`, `is_deleted` | UInt64, UInt8 | `version` is a `seq`; a delete writes the row again with `is_deleted = 1` |

- Writes are idempotent by `id`: create, update (read the current row by
  `id`, write it back with changes and a new version), delete (tombstone).
  A create of an ID, including a tombstoned ID, keeps its first-write identity.
  `FINAL` reads hide deleted content; first-write lookup includes retained
  tombstones. All product writers (single, batched, annotation and replay)
  serialize feedback IDs across processes through transaction-scoped Postgres
  advisory locks. Locks use at most 256 sorted stripes per workspace; unrelated
  IDs can share a stripe without changing their data. Locks span preparation,
  archive durability and trace-store completion, and are released on crash. They
  are held on a connection pool of their own, so a stalled store reaches no route
  beyond feedback writes; annotation submissions keep them on their own
  transaction, as ADR 0018 orders.
  The trace store remains independent of Postgres; its low-level prepare/write
  operations require this caller-held serialization.
  Pre-existing IDs with several historical filings choose the earliest retained
  `created_at`, then version, then full filing tuple; old rows are not rewritten.
  This is a deterministic recovery policy, not a reconstruction of an unrecorded
  historical commit order. While such an ID has a live row at another filing,
  creates continue the newest live row, as updates do, so the ID stays one live
  row; once deleted, it returns to the earliest retained filing.
- Mapping version 4 records resolved feedback rows as internal `orrery-feedback`
  companion archive records while retaining each original request body unchanged.
  The original envelope's `feedback_materialized: true` means replay must use
  those companions for feedback and decode only its run operations. All required
  records and writes must finish before acknowledgement. This freezes first
  filing even when run identities arrive later or replay record order differs.
  Native feedback already archives its resolved row and needs no companion.
  Versions 1–3 without this marker keep their historical raw-feedback replay
  behavior, including live-only filing lookup after deletion. Applying the new
  policy to old raw records requires a fresh replay target (§8.4).
- Annotation-queue submissions put `queue_id` and `item_id` in
  `source_metadata`.
- **Feedback configs** (Postgres `feedback_configs`, one per workspace and
  key): `continuous` (optional `min` < `max`, optional labeled points
  within them), `categorical` (at least two categories with distinct
  values and labels, no bounds) or `freeform` (neither); categories
  compare in any order. They are set through `/api/v1/feedback-configs`,
  or by the first feedback of a key without one that carries a
  `feedback_config` (LangSmith's rule). Feedback on a key with a config
  must carry exactly that config if it carries one, and fit it: a
  continuous score within the bounds (booleans as 1 and 0); a categorical
  score equal to a category's value and a value equal to a category's
  label (a string) or value (a number); freeform anything; feedback
  without score and value always fits. Feedback that does not fit is
  **refused**, as LangSmith refuses it, never stored with a flag: 422
  from LangSmith's `POST /feedback` and `PATCH`, 400 from orrery's API,
  dropped and counted (`invalid_feedback`) from a multipart request.
  Changing a config leaves stored feedback as it is; an update is checked
  only when it changes the score or value, so such feedback can still
  be annotated. Feedback filed under a project or start time the client
  named wrongly (its run not stored yet) stays filed there.
- **Feedback stats** (per run, thread, project or experiment), per key:
  `{"n": count, "avg": mean score or null, "values": {"<value>": count},
  "errors": count, "comments": count}`; booleans count as 1/0 in `avg`;
  a value is counted under its label (a string as is, another value as
  its compact JSON text) when that text is at most 256 bytes long: longer
  values (free text, LLM rationales) count in `n` only. Stats are
  bounded whatever the feedback holds (computed in ClickHouse): at most
  100 keys per run, thread, project or experiment (those with the most
  entries, then by key) and at most 20 labels per key (the most frequent,
  then by label). A project's stats are over the feedback on its runs
  (and, separately, on the project itself).
- **Run filters** select runs with feedback on a key, optionally with a
  score condition and a value condition met by the same entry
  (`FilterFeedback` in `api/openapi.yaml`; LangSmith's `feedback_key`,
  `feedback_score`, `feedback_value`).

## 11. Datasets, examples and experiments

- **Dataset** (Postgres `datasets`): name (unique among the workspace's
  live datasets), description, `data_type` (`kv`, `llm`, `chat`), optional
  input/output JSON schemas and LangSmith's `transformations` (stored and
  returned as sent, not enforced or applied yet:
  [ADR 0012](../adr/0012-dataset-schemas-are-stored-not-enforced-yet.md)),
  metadata, `latest_version` (0 until the first example write). A delete
  is soft: the name is free again, experiments keep their link, and
  neither the dataset nor its examples are readable any more.
- **Versions:** each write (one multipart request, one legacy JSON
  request, one orrery API create, update or delete) is applied **all or
  nothing** as the next `dataset_versions.version` of the dataset it
  changes (a bulk delete that names examples of several datasets makes
  one version of each, in one transaction). Writes of a dataset are
  serialized, so versions follow commit order. A version's `created_at`
  is its `as_of`: the commit time **cut to milliseconds**, and at least
  one millisecond after the previous version's, so versions are strictly
  ordered in time and an `as_of` round-trips through the JS SDK's
  millisecond `Date` as well as Python's microsecond `datetime`. Tags
  point at versions; `latest` is implicit. "As of" a timestamp means the
  newest version created at or before it, for reads and for setting a tag
  alike; a time before the first version reads an empty dataset. An
  example's `modified_at` is the `created_at` of its revision's version
  (written in the same transaction); a dataset's `modified_at` is the
  later of its row's last update and its latest version's `created_at`.
- **Examples:** a stable `examples` row plus immutable `example_revisions`
  valid for `[version_from, version_to)`; an update closes the current
  revision and opens one; a delete only closes it (tested). Fields:
  `inputs`, reference `outputs`, `metadata`, `splits`, `source_run_id`,
  attachments. Example ids are unique per workspace; an example never
  moves to another dataset, and creating an id that exists follows
  [langsmith-compat 7.2](langsmith-compat.md#72-examples) (409, or a
  reopen of a deleted example of the same dataset on the same row).
  `created_at` is the client's (LangSmith sends one) or the version's
  time, and never changes, also not on a reopen.
- **Splits:** an example belongs to 1 to 64 distinct splits, each named by
  1 to 256 bytes without control characters, in the order given, duplicates
  dropped before counting. `base` is the default split: an example left with
  no other split is in it. It is also an ordinary name a write may give,
  alone or with others. The store does not record whether `base` was given
  or defaulted, so reads, split filters and experiments treat both alike.
  A write's splits are its `split` (`splits` on `/api/v1`), else its
  `metadata.dataset_split` (a string or a list, never stored as metadata),
  and they replace the example's splits. A write with neither is in `base`
  on a create and keeps the splits on an update; a `null` counts as absent,
  except that a `/api/v1` PATCH refuses `splits: null`. An empty list is a
  value, not an absence. On the LangSmith surface it leaves the example in
  `base`, and an empty `split` still wins over `metadata.dataset_split`.
  `/api/v1` answers **400** for an empty `splits`, and for an empty
  `metadata.dataset_split` without `splits`. Splits are returned to the SDKs
  as `metadata.dataset_split` (always a list), so writing that key back sets
  the splits: a current read's list keeps them, and a stale one (an `as_of`
  read, or a read before another write) restores the list it holds.
- **Attachments:** name (1 to 1,024 bytes without control characters,
  periods allowed) → content type (at most 255 bytes), size, BLAKE3 and
  blob key; at most 100 per example (a write that would leave more is
  refused) and 1,000 uploaded per write. An update
  without `attachments_operations` keeps every attachment and adds its
  new ones (a new one replaces one of the same name); with it, only the
  attachments it `retain`s or `rename`s survive, plus the new ones, which
  win a name clash. Naming an attachment the example does not have, or
  keeping two attachments under one name, refuses the write.
- **Order:** example lists are newest first by the example's
  (`created_at`, `id`), at every version.
- **Counts:** each write keeps the dataset's example count and per-split
  counts at the latest version, so reading a dataset (its
  `example_count`, its splits) never scans its examples.
- **Example from a run:** `source_run_id` set; with `use_source_run_io` the
  server copies the run's merged `inputs` and `outputs` (full values,
  offloaded ones read from the blob store) and every attachment of the run
  (copied inside the blob store); `use_source_run_attachments` copies the
  named ones only.
- **Experiment:** a `projects` row with `kind = 'experiment'`,
  `reference_dataset_id` (a live dataset of the workspace when it is
  created) and `reference_dataset_version` (the dataset's latest version
  at creation, none while it has no version; re-resolved to the newest
  version created at or before `extra.metadata.dataset_version` whenever
  an update sets that key to a time, as the SDK's final PATCH does). Its
  **root runs carry `reference_example_id`**; with repetitions, several
  root runs share one example. The progress hints the SDK sends at
  creation (`num_examples`, `num_repetitions`, `evaluator_keys`) are kept
  in `extra.__progress`, which orrery owns (clients cannot write it); the
  SDK's final PATCH adds `ended_at` there
  ([langsmith-compat 5](langsmith-compat.md#5-projects-sessions-p1)).
  Experiments are created by the SDK's `evaluate()` or orrery's runner
  (`POST /api/v1/experiments`). The latter pins a nonempty dataset version
  and evaluator revisions, stores its configuration in `experiment_runners`
  and executes target jobs through the LLM proxy. Its status and progress
  come from the runner and its owned jobs, rather than the SDK activity
  heuristic below.
- **Experiment status.** The SDKs never set `end_time`, so the status the
  orrery API reports is derived from run activity, where an experiment's
  *last activity* is the latest server receive time of an event of its
  runs (its creation time without runs), so producer clocks do not
  matter:
  1. `finished` when the project has an `end_time`;
  2. else `running` when one of its root runs is open (neither ended nor
     failed) and its last activity is less than **1 hour** old (an open
     root run silent for longer is abandoned; heartbeats will count as
     activity);
  3. else `finished` when the SDK ended it (`extra.__progress.ended_at`
     is set): no root run is open at this point, so runs the SDK still
     had queued when its final PATCH arrived reopen the experiment until
     they end;
  4. else `running` when its last activity is less than **5 minutes**
     old (an experiment between two examples, or a client that does not
     send the final PATCH);
  5. else `finished`.

  Once finished without a stored `end_time`, its end time is the latest
  end time of its root runs.
- **Evaluator runs** are separate traces in the workspace's tracing project
  named **`evaluators`**, for the SDK's `evaluate()` and for orrery's own
  evaluator jobs alike (created on first use, like any project named by a
  run); feedback links to them through `source_run_id`. Runs written by a job
  carry `extra.metadata.orrery_job_id`, and online rules skip such runs, so a
  rule on the `evaluators` project cannot feed itself.
- **Evaluators and rules** ([ADR 0016](../adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md),
  `api/openapi.yaml`): every create and replace of an evaluator writes an
  immutable revision, which jobs name; a judge's prompt templates use
  `{{ path }}` variables (`inputs`, `outputs`, `reference_outputs`,
  `metadata`, then keys; `docs/contracts/evaluator-templates.json`); its
  output schema's properties are its feedback keys (a boolean or number
  answer is the score, a string the value) except the `comment_field`,
  whose text is every entry's comment. A code evaluator returns
  `{"key", "score", "value", "comment"}` or `{"results": [...]}` with keys
  among its declared `feedback_keys`. Feedback written by an evaluation
  has source type `model`, `source_run_id` the evaluator run, `extra`
  naming the evaluator (`id`, `revision`, `name`), the job and the rule,
  and `extra.error: true` with the message as comment for an evaluator
  error. A rule samples run `r` when the first 8 bytes of
  `SHA-256("orrery/rule-sample/v1" ‖ rule id ‖ r)` (ASCII domain with no
  delimiter, then each UUID as 16 network-order bytes, rule before run), read
  as a big-endian u64, converted to IEEE-754 binary64 with round-to-nearest
  ties-to-even, then divided by binary64 2^64, are strictly below its
  binary64 sampling rate. Equality is not selected; rate 1 always selects,
  rate 0 selects none (configuration requires `(0,1]`). This is sampling v1:
  an integer-threshold alternative requires a new version. Fixed independent
  vectors are in [rule-sampling-v1.json](rule-sampling-v1.json); its jobs' idempotency key is
  `rule:{rule_id}:run:{run_id}:evaluator:{evaluator_id}`.
- **Experiment aggregates** (computed in ClickHouse over every start time
  a run of the experiment can have, as LangSmith session stats are):
  `run_count` (its root runs that carry a `reference_example_id`),
  `error_count` and `error_rate` of those, their latency p50 and p99 (the
  deterministic quantiles of project stats), `example_count` (the distinct
  examples they reference), tokens and cost summed over its model runs
  (the totals of its traces), `feedback_stats` (feedback on those root
  runs, per key as in [section 10](#10-feedback)) and
  `summary_feedback_stats` (the project-level feedback that summary
  evaluators write with `run_id` null). `repetitions` is the SDK's
  `num_repetitions` (1 when not given).
- **Comparison:** experiments on one dataset (1 to 10) are compared per
  `reference_example_id`, computed in ClickHouse:
  - **Rows** are the examples that a root run of at least one of them
    references, ordered by example id (UUID byte order) and paged with a
    cursor after the last example id of a page (1 to 200 rows; a page
    stops before the example that would take it past 2,000 runs, but
    holds at least one).
  - **Per experiment and row:** its root runs for that example, earliest
    first by start time and id (at most 100 per experiment and example),
    each with its status, outputs and error previews (the first 2,048
    Unicode scalar values), latency, tokens and cost (its trace's totals, the root
    run's rollup) and its feedback entries per key (newest first, at most
    50 per key and 100 per run, by key), with the evaluator run each came
    from; an entry's comment is cut to its first 500 Unicode scalar values
    and its value left out when its JSON text is longer than 500 bytes (flagged
    `truncated`; the entry itself has them whole). A page holds at most
    10,000 feedback entries: it stops before the example that would take
    it past them, and an example that alone has more is a page of its own
    with its first 10,000 (`feedback_truncated`).
  - **Example previews:** the example's inputs and reference outputs (the
    first 2,048 Unicode scalar values of their JSON text) at the comparison's
    version, the newest `reference_dataset_version` of the compared
    experiments (the dataset's latest when none has one): the revision
    valid at that version, else the example's newest revision before it,
    else its first. Null for an example that is not in the dataset, for a
    deleted dataset, and for offloaded values (over 64 KiB).
  - **Aggregates** of each experiment as above, on every page. A
    `feedback_keys` list restricts the feedback of rows and aggregates.

## 12. Postgres schema

Migrations: [`crates/orrery-meta/migrations/`](../../crates/orrery-meta/migrations/)
(embedded as `orrery_meta::MIGRATOR`; one sequence for metadata and the job
queue).

| Table | Purpose and key rules |
| --- | --- |
| `organizations`, `workspaces` | Tenancy. Workspace names unique per organization. Inserting a workspace also creates its `default` tracing project (trigger; tested). The first organization ever created is the instance's default organization and the first workspace of an organization is its default workspace (`is_default`, set by triggers that serialize concurrent first inserts; tested): local mode acts in them. |
| `api_keys` | `prefix` (`orr_` + 12 base32 chars, unique) and `secret_sha256` (32 bytes); the key is `<prefix>_<secret>`. Never the secret. Revoking a key, changing its expiry or deleting it notifies `orrery_cache` with `api_key:<prefix>` (migration 0013; tested), so every process forgets its cached record. |
| `worker_tokens` | Like `api_keys` with prefix `orrw_` and no workspace: the credentials of eval worker fleets for the worker API (migration 0011). Never the secret (tested). Revoking or deleting one notifies `orrery_cache` with `worker_token:<prefix>` (migration 0013; tested). |
| `workspace_keys` | Per-workspace data keys wrapped with the master key (`master_key_id`, 48-byte `wrapped_key`, 12-byte `nonce`); one active per workspace. A shredded key is overwritten, retired and marked `shredded`. |
| `provider_credentials` | BYOK endpoint (`base_url` of at most 2 KiB, `default_model`, non-secret `extra_headers`), rate limits (`requests_per_minute`, `tokens_per_minute`, migration 0012) and `secret_ciphertext` + `secret_nonce` under `workspace_key_id`. No plaintext column, and no row holds the plaintext (tested). |
| `projects` | Tracing projects and experiments, keyed by `(id, workspace_id)`; name unique per workspace among live projects (the 409); `extra` (LangSmith session extra); `reference_dataset_id`/`reference_dataset_version`; `heartbeat_ttl_seconds` reserved; `name_since` (when the current name was given, NULL for a name held since creation). `project_names` keeps each name a rename replaced, with the times it was given and taken away, for replay ([8.4](#84-raw-event-archive); migration 0038, kept by a trigger on every rename; tested). Renaming or deleting a project notifies `orrery_cache` with `project:<workspace id>:<project id>` (migration 0013; tested), so every process forgets its cached lookups. |
| `datasets`, `dataset_versions`, `dataset_version_tags`, `examples`, `example_revisions`, `dataset_splits` | [section 11](#11-datasets-examples-and-experiments). Example `inputs` / `outputs` are canonical JSON text (`CHECK (… IS JSON OBJECT)`), not `jsonb`, because `jsonb` rejects `\u0000` (tested). Offloaded example payloads: JSON column NULL, `*_ref` pointer. In the `jsonb` columns (example `metadata`, project `extra`, dataset `metadata`) and in dataset and project descriptions, NUL characters are replaced by U+FFFD at write (query values holding NUL are read with U+FFFD as well; names, tags and model patterns refuse it). `datasets.example_count` and `dataset_splits` (examples per split, no row for an empty split) count the latest version and are kept by every example write (tested against a recount); each revision carries its example's `created_at` (`example_created_at`, filled by a trigger when a writer leaves it out), the order of example lists, which are read in index order (migration 0009). |
| `feedback_configs` | Per workspace and key: continuous, categorical or freeform. |
| `evaluators`, `evaluator_revisions` | `llm_judge` (prompt messages, output schema, model; requires a credential while live) or `code` (source, limits, declared keys); the definition is JSON text (`CHECK (… IS JSON OBJECT)`), not `jsonb`, so a judge's output properties keep their order (migration 0014). Each create and replace writes the next immutable revision; a delete is soft (the name is free, the credential released unless a running experiment pinned it, the rules deleted, their queued jobs cancelled), and revisions stay readable for the jobs that name them (tested). A revision keeps its credential without a foreign key, so history never blocks deleting the credential; `experiment_runner_credentials` (migration 0027) is what a running experiment retains. |
| `evaluator_rules` | `project` (online: filter AST, sampling rate), `dataset` (every experiment of a dataset), `experiment` (one experiment, from its first run); a grace period; the fresh (`watermark`, `watermark_start_time`, `watermark_run_id`) and settle cursors, moved only from the position a page was read from (tested); a backfill's range, status, position (project and runs-query cursor), counts and stop reason (migration 0025); the scheduler's last tick and error and the runs and jobs of its scans (migration 0014). |
| `experiment_runners` | orrery's runner ([ADR 0017](../adr/0017-orrery-s-experiment-runner.md)), one row per experiment it started, keyed like its project: the pinned dataset version and splits, the target (JSON text, as its jobs carry it), the pinned evaluator revisions, repetitions, the concurrency window, the planned runs, the cursor through the items (an example's place in the dataset's order and the repetition), whether every item was enqueued, the state (`running`, `finished` or `cancelled`, `finished_at` set exactly when not running), the time of the last retry request (migration 0016; tested) and why it stopped (`stop_reason`, stamped by the dataset fence; migration 0026). `jobs_experiment_progress_idx` supports counting an experiment's own jobs (its targets and its evaluators', not its rules') by kind and status. Migration 0017 records that ownership as `jobs.runner_owned`, so deleting a rule and clearing its job's `rule_id` cannot transfer that job into runner progress or cancellation. |
| `annotation_queues`, `annotation_queue_rubric_items`, `annotation_queue_items` | Queues, ordered rubric bound to workspace feedback configs, items targeting a run (`run_id`, `trace_id`, `run_start_time`) or a thread (`project_id`, `thread_id`); status `pending`/`completed`/`skipped`. Migration 0018 adds queue `reservation_seconds` (default 900, 1–86400) and item `reserved_by`/`reserved_until`; only pending items may hold reservations. Queue-row locks serialize reservation renewal, membership changes and reviews across API processes (tested). |
| `agent_replays` | An edited step of a trace that an agent is run again from ([ADR 0045](../adr/0045-replay-an-agent-from-an-edited-step.md); migration 0041): `trace_id`, `run_id`, which side was `edited` (`inputs` or `outputs`), the `edit` as JSON text (`CHECK (… IS JSON OBJECT)`, so numbers and `\u0000` come back as sent; tested) and the project the new traces go to. Written once. Not a replay of the raw archive ([8.4](#84-raw-event-archive)). Refused for a trace being deleted, and removed by its deletion pass ([4.4](#44-personal-data); tested). |
| `model_prices` | Per model pattern and optional provider, in USD per million tokens, with optional per-token-type breakdowns (`input_price_details`, `output_price_details`: JSON objects of non-negative numbers); `source` `api` (workspace rows, at most 500 per workspace: 409 beyond; creates of a workspace are serialized by an advisory lock), `seed` or `openrouter` (global rows only); added, never changed, so costs are reproducible as of a receive time; workspace rows override global ones ([section 9](#9-tokens-and-cost)). |
| `jobs`, `job_groups`, `rate_limit_buckets` | The queue: kind, payload, grants (what the job key allows), workspace, priority, fairness key, rate-limit (provider) keys, estimated units, attempts (the lease epoch) and `requeues` (leases that ended because orrery could not answer, which consume no attempt: `attempts - requeues` counts against `max_attempts`; `renewed_at`, when the lease was last taken or extended; migration 0039, [ADR 0039](../adr/0039-attempts-are-consumed-only-by-a-jobs-own-failures.md), tested), `run_after`, `locked_by`/`locked_until`, the current lease's job key hash (`lease_key_sha256`, set exactly while leased) and unused reservation (`lease_reserved`; `lease_call_open` while a call of the lease uses it, so a second open call reserves anew; migration 0040, tested), the usage of its LLM calls, its rule and experiment (cleared, not cascaded, when they are deleted; a deleted rule's queued jobs are cancelled first), when it was first leased (`first_leased_at`, kept across attempts; migration 0015), unique `(workspace_id, idempotency_key)`; leases with `FOR UPDATE SKIP LOCKED` (tested). A trigger notifies `orrery_jobs` with the kind when a job becomes eligible now. Buckets count `requests` or `tokens` (migration 0010). Terminal rows are compacted past the retention period ([section 12.2](#122-terminal-job-retention)). |
| `job_receipts` | One row per admitted idempotency key, primary key `(workspace_id, idempotency_key)`, with the `job_id` that holds it (unique): a `BEFORE INSERT` trigger on `jobs` claims the key and drops a duplicate insert, and enqueue resolves a taken key to that id (migration 0021; tested). Compaction fills the rest from the job row and sets `compacted`: kind, outcome, priority, `runner_owned`, origin rule and experiment, usage (`prompt_tokens`, `completion_tokens`, `llm_calls`), `created_at` and `finished_at`; never payload, result, error text or grants. Kept until workspace erasure (cascade). Rule and experiment counts read compacted receipts through covering partial indexes (migration 0029; tested). |
| `job_audit` (view) | Live jobs and compacted receipts in one relation, a receipt's origin rule and experiment standing for the job's (migration 0021). Kept for the previous binary; the count reads of this version name only the columns they group by, because the view's branches differ in column types and Postgres reads every column of it. |

### 12.1 Deletion fences and retained history

Deleting a project or other business object is a fence, not erasure; trace
deletion and workspace erasure are defined in [4.4](#44-personal-data). Metadata tombstones
must never be resurrected by deferred ingest or a worker. Deletion and admission
of dependent work serialize in Postgres; cleanup after acknowledgement alone is
insufficient. Immutable inputs and permitted output targets determine whether an
already leased job may finish. Historical results remain inspectable where their
normal read scopes survive. [ADR 0022](../adr/0022-dependency-deletion-fences.md)
defines the transaction boundary; no atomic Postgres/ClickHouse commit is assumed.

| F-DEL | Required outcome |
| --- | --- |
| 1 Project → online rule | Deleting a project disables its rules, ends their running backfills (`status: done`, `stop_reason: target_deleted`) and fences new jobs before acknowledging deletion; queued jobs are cancelled. A leased rule job may finish (row 10). `done` with a `stop_reason` means the range was not fully scanned. A rule whose target is deleted cannot be enabled or backfilled (404); pointing it at a live target may, and a new backfill clears the reason. |
| 2 Project → AQ item | Items targeting the deleted project are unavailable: lists, `item_counts` and the SDK queue size omit them, `next` skips them, and submission returns 404. |
| 3 Project → experiment | Deleting an experiment project cancels its runner and queued work; SDK writes naming that ID fail under normal ingest rules; comparison returns 404, never 5xx. |
| 4 Project → deferred ingest | Deferred operations retain the LC §4.7 resolution deadline and name/default fallback and never resurrect the deleted ID. A LangSmith `patch` of a run started before its project was deleted completes that run under the tombstoned ID, whether it names no project or the deleted project's name, even if that name now resolves to a live project; it creates no project and splits no row (LC §4.7). A patch naming the deleted ID is refused by the LC §4.7 rejection policy, and the run stays open under the tombstone. These runs appear in no project query or statistic and stay readable by run and trace id until the trace store erases them or a replay omits them. A `post` naming the name is an ordinary create. OTLP has no update operation: each span resolves its own project with no identity lookup, so a span of a known run can form a separate row (section 3.1). Replay drops every update of a run whose create it refused, whatever project the update names and in whatever order the nodes' records replay, up to the limit in section 8.4, and such an update never reaches `default`. |
| 5 Dataset → rule | Deleting a dataset disables its rules, ends their running backfills as in row 1 and fences further jobs against its examples. |
| 6 Dataset → runner | Pending targets terminate with `dataset_deleted`: queued jobs fail, and items the concurrency window held back count as failed targets once the runner stops. `progress.stop_reason` is `dataset_deleted` for every experiment that was running when its dataset was deleted, however it ended. Leased targets may finish only from already materialized input, and missing input is a non-retryable terminal error. A leased target that completes after deletion keeps its run but gets no evaluator jobs. Evaluator jobs already queued are not cancelled: their example read returns 404 and the run receives error feedback. Retrying an experiment whose dataset is deleted returns 409. |
| 7 Dataset → AQ default | Queue metadata remains readable; a submit requesting the deleted default dataset returns 404 before feedback or item-state writes. |
| 8 Dataset → from-runs write | Dataset deletion and example commit serialize: deletion first gives 404 with no example; commit first may succeed and is then hidden by deletion. |
| 9 Evaluator → rule | Deleting an evaluator removes its rules and cancels those rules' queued jobs; leased jobs retain their pinned revision. A running experiment pinned the revision and keeps evaluating with it until it ends. |
| 10 Evaluator → leased job | A leased job may read its pinned revision and produce its deterministic feedback once while its grant and target remain valid. A target stays valid while its run is readable by id; a project tombstone alone does not invalidate it, and the job's feedback is accepted with the tombstoned project hint dropped (row 17). Project deletion revokes runner-owned leases (row 3). |
| 11 Credential → configuration | A credential referenced by a live evaluator, or by a running experiment's target or pinned evaluator revisions, cannot be deleted (409; `details.experiment_ids` names up to ten running blockers). Finishing or cancelling the experiment releases it. Changing the secret and shredding workspace keys stay allowed; later use then follows row 12. |
| 12 Credential → old job | After live references are released, deletion is allowed; a later proxy call returns 422 and the worker records non-retryable credential-unusable feedback. |
| 13 Feedback config → feedback | Without a config, new feedback is untyped; deletion never retroactively invalidates feedback, but an active rubric reference blocks config deletion with 409. |
| 14 AQ → reservation/items | Deleting a queue removes its items/reservations and makes later submissions 404; previously submitted feedback remains. |
| 15 Rule/experiment → job | Deletion clears job `rule_id`/`experiment_id` associations without deleting job history, including soft deletion; keep immutable provenance separately. |
| 16 Worker token → lease | Revocation rejects subsequent worker requests (401); abandoned leases expire and are reaped normally. |
| 17 Project → run feedback | Feedback targeting a run of a deleted project is accepted while the run is readable by id; it appears in no project read and survives a replay that omits the run. Project-level feedback on a deleted project is refused. The orrery API refuses a tenant caller naming a deleted project (404); LangSmith and leased job keys drop that hint on run feedback. |
| 18 Experiment → dataset rule | Deleting one experiment of a live dataset leaves the dataset's rules enabled. Their scans and backfills skip it and no job is enqueued for it. |
| 19 Trace → late events | A span, create or update of a fenced trace ([4.4](#44-personal-data)) is dropped on every path, counted as `trace_deleted`; replay honours the tombstone whatever the receive order. |
| 20 Trace → deferred update | A deferred update of a fenced trace is dropped before it can resolve or reach `default`. |
| 21 Trace → feedback | Feedback naming a fenced trace, or a run of one, is refused (404) or dropped and counted. |
| 22 Trace → job read | A leased job's read of a fenced trace or of a run of one answers 404. |
| 23 Trace → AQ item | A deletion's pass removes the trace's annotation queue items. |
| 24 Trace → queued or leased job | Queued jobs naming the trace are cancelled by its pass; a leased job's writes are refused by the fence. |
| 25 Trace → judge trace | The judge traces its feedback names through `source_run_id` when they are the trace of an orrery job, and the job traces of jobs that named it, are deleted with it. A source run a client set is not. |
| 26 Trace → example | Dataset examples made from the trace are retained; `source_run_id` stays as a bare id. |

A database deadlock or serialization conflict is retryable service unavailability
(503), with no partially committed metadata operation. Clients retry the same
idempotent operation. Queue provenance survives clearing mutable associations;
older history whose association was already cleared cannot recover that missing
identity retroactively.

### 12.2 Terminal job retention

[ADR 0023](../adr/0023-terminal-job-retention.md) and
[ADR 0033](../adr/0033-compact-terminal-jobs-by-default.md). Terminal detail is
kept `ORRERY_JOB_RETENTION_DAYS` (1-36500, default 30). The horizon bounds job
detail only, not traces, feedback, blobs, runner targets or the raw archive.

- **Eligible:** a `succeeded`, `failed` or `cancelled` job whose `finished_at`
  is strictly before the cutoff, now minus the retention by the database's clock
  (tested at minus, equal and plus one microsecond). A job of an experiment
  runner is eligible only once that runner is not running and its own
  `finished_at` is strictly before the cutoff as well (tested). Queued and
  leased jobs never are.
- **Compaction:** one job per transaction, the runner's row locked before the
  job's, a job locked by another transaction skipped. The receipt is upserted
  from the job row, a missing or misattributed receipt repaired, and the row
  deleted only once exactly one receipt row was written (tested). A job whose
  receipt cannot be written is left in place and logged, and the run goes on
  with the jobs after it and ends as `error` (tested).
- **After compaction:** `GET /jobs/{job_id}` is 404, `GET /jobs` omits the job,
  a job retry is 409, cancel and worker calls find no job, an experiment retry
  that needs a compacted failure is 409, and `last_job_error` no longer reflects
  it. Enqueueing the key again returns the original id with `created: false`
  and runs nothing, whatever the outcome; a backfill skips the run. A live
  rule's or experiment's counts by status and the retained usage do not change
  (tested).
- **The run:** hourly in the `worker` and `all` roles, one process at a time
  under an advisory lock, passes of at most 500 until a pass finds fewer,
  compacts none, or 30 minutes are spent. Each run is logged and counted by
  outcome (`ok`, `partial`, `error`, `held`; [architecture section
  15](../architecture.md#15-self-observability)). `ORRERY_JOB_COMPACTION_ENABLED`
  is false by default until the gates of ADR 0033 pass; a held run compacts
  nothing and samples the backlog.

## 13. Portable quantile sampling v1

Project statistics and experiment latency aggregates use
`orrery/quantile-sample/v1`. For each metric, take eligible non-null measurements
of the selected merged runs. Keep all observations through 8,192; above that
keep the 8,192 smallest `(SHA-256 digest, identity bytes)` pairs. The digest
input is ASCII `orrery/quantile-sample/v1`, NUL, ASCII metric name
(`latency_ms` or `first_token_ms`), NUL, then identity bytes: workspace, project,
trace and run UUIDs (16 bytes each in network order), followed by signed i64
start time in big-endian Unix microseconds. Digest bytes compare unsigned
lexicographically; identity bytes break digest ties. Sample each metric
independently. Selection is independent of value, arrival order, partitions
and query-plan parallelism.

Sort the sampled measurement values numerically. For quantile probability p,
R7 interpolation uses h=(n−1)p, i=floor(h), and
`value[i] + (h−i)*(value[min(i+1,n−1)]−value[i])`; n=1 returns its value,
n=0 returns null. The values are the exact durations in whole microseconds,
and the arithmetic is exact: an answer is that value rounded to 1 µs, three
decimals of a millisecond, half away from zero. Rounding resolves the binary
floating point an engine computes in, so any engine, including a future one
behind the storage trait, may differ from the exact value by at most 1 µs, and
only where the exact value is a rounding tie or within the binary64 error of
one: within `2^-52*(n*|b-a|+4*(|a|+|b|))` ms of it, for the two values a and b
interpolated. Latency p50/p99 share their sample. Totals compute their own
sample across the selected range, not an aggregate of bucket percentiles.
This accepted change replaces the prior ClickHouse-specific deterministic
reservoir at rollout; existing events and archive mappings do not change.
See [ADR 0027](../adr/0027-portable-quantile-sampling.md).

### Statistics bucket boundaries

Stats return every UTC Unix-epoch-aligned interval intersecting `[from,to)`,
including pre-epoch intervals. Bucket `start` is its true aligned boundary;
partial first/last buckets include only runs in the requested range. Empty
buckets have zero run, error and token counts, with null error rate, quantiles
and costs. Totals sum additive fields but recompute rates and quantiles over
all selected runs. An open-only bucket has null latency quantiles; usage still
counts model runs under the usual root/count policy.

### Preview length units

The 2,048-scalar list, thread and comparison preview limit counts Unicode
scalar values of the serialized JSON text, including quotes and escape
characters. A comparison feedback entry's 500-scalar comment cut counts the
same unit, on the comment text. It does not count UTF-16 units or grapheme clusters: an astral
character counts once, while combining marks and each scalar of a ZWJ emoji
sequence count separately and may be cut apart. Offloaded run payload previews
remain limited to 8,192 UTF-8 bytes, cut before an incomplete scalar. Full-value
reads retain their complete payloads.

## 14. Open items

- Whether to add a "settled runs" table and per-minute rollups for stats
  (architecture open question 7); the merge rule above does not change.
- Per-key merging of `metadata` and `tags` is not done in v1 (whole-field).
- The OTLP attribute names of Langfuse and Traceloop were confirmed with
  captured exports (Langfuse 5.0.4; Traceloop 0.62.4, whose OpenAI
  instrumentation emits the current GenAI attributes while its Ollama
  instrumentation still emits the indexed `gen_ai.prompt.{i}.*` form). A
  correction is a new rule version, not a schema change.
- Prices that depend on the prompt size (tiers) or a cache write's lifetime,
  and per-request charges, are not modeled; the base per-token price applies.
- Replaying old records under later rules is not implemented: `orrery replay`
  applies each record's recorded rules. It needs an explicit version
  (`--rules N`, never "current", whose meaning changes with the binary), a
  fresh target, and a per-workspace record of the rules applied, which every
  later replay of that workspace honors; without that record a later replay
  would restore the old mapping under the same merge keys.
- Trace `root_state` filters without `present`, rootless counts and threads
  ([5.7](#57-traces-without-a-root)) skip a trace with a root row in their
  projects and range. A losing identity
  ([3.1](#31-run-identity)) with no parent is such a row. That is seen when both
  identities of the run are in scope. When the selected one is outside it, the
  trace stays out of those reads, though a read with no `root_state` filter
  lists it. Telling the two apart takes a read of every trace with a root.
  Missing-parent root-only run listings (ADR 0041) instead keep a conservative
  parented-trace candidate set and check selected identities over each whole
  trace, so losing local roots do not suppress those listings.
- A deleted project's runs stay in the trace store
  ([12.1](#121-deletion-fences-and-retained-history)), and whole-trace reads
  count them. `POST /traces/query` and `POST /runs/query` do not check that a
  project is live, so a deleted project's id still lists its runs and traces. A
  trace headed in a deleted project has no entry under a live project that holds
  its other runs, while that project's stats count their usage. Which of these
  should change is not decided.

### Time authority clarification (campaign C1)

Server receive time determines activity and the SDK experiment heuristic;
Postgres time fences leases and reservations; monotonic time measures elapsed
deadlines. The one-hour open-root and five-minute idle thresholds retain strict
"less than" comparisons and late-event reopening. Heuristic `finished` is not
an agent-termination guarantee. Scheduler grace determines eligibility, while
cadence, backlog and provider scheduling determine actual execution latency.
[ADR 0026](../adr/0026-domain-time-authority.md) defines clock skew and explicit
backfill recovery for writes delayed beyond both scheduler cursors.
