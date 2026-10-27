# 0005. LangSmith SDK wire compatibility and OTLP as the ingest protocols

- **Status:** Accepted; partially superseded by [0010](0010-checked-in-contracts.md):
  the `/langsmith` surface and its priorities are those of
  `docs/contracts/langsmith-compat.md`, which makes the SDK's annotation-queue
  endpoints P2 (orrery's queues are managed through `/api/v1`)
- **Date:** 2026-10-27

## Context

orrery's first goal is LangSmith core parity: a team using the official
`langsmith` Python or JS SDK should be able to switch by changing
`LANGSMITH_ENDPOINT`, including tracing, feedback, datasets and `evaluate()`.
At the same time, OpenTelemetry is the vendor-neutral standard, and agent
frameworks increasingly emit OTel spans with GenAI semantic conventions or
OpenInference attributes.

What the research established (the Python SDK source was read at commit
`290f06a`, 2026-10-16):

- The SDK authenticates with `x-api-key` and reads `GET /info`, whose
  `batch_ingest_config` and `instance_flags` steer its batching and
  compression.
- It prefers `POST /runs/multipart` (one part per run plus separate parts for
  large fields, attachments and feedback, optionally zstd-compressed) and falls
  back to `POST /runs/batch` when multipart returns 404. Single
  `POST /runs` and `PATCH /runs/{id}` also exist.
- HTTP 409 on create is treated as success, which makes re-sends idempotent
  from the client's view. `post` and `patch` operations for one run are
  coalesced client side when both are queued. `dotted_order` encodes start
  time and ancestry; run ids default to UUIDv7.
- The SDK also has an OTel mode that exports to `{endpoint}/otel`.
- OTLP 1.11 is stable: servers must accept gzip, should limit requests to
  64 MiB, report partial success, and signal backpressure with `UNAVAILABLE`
  plus `RetryInfo`.
- The OTel GenAI conventions moved to their own repository in May 2026 and are
  still "Development" status and changing; OpenInference is stable.
- Langfuse deprecated its proprietary ingestion API in favor of OTLP (Cloud
  sunset 2026-11-16), so Langfuse compatibility now means OTLP plus
  `langfuse.*` attributes.

## Decision

orrery accepts two first-class ingest protocols, both mapped onto the run event
model ([ADR 0003](0003-clickhouse-with-an-event-model.md)):

1. **A LangSmith-compatible REST surface** mounted at `/langsmith`
   (`LANGSMITH_ENDPOINT=http://<host>:8484/langsmith`):
   - paths and JSON shapes mirror LangSmith; nothing orrery-specific is added
     under this prefix;
   - `GET /info` advertises a `batch_ingest_config` and `instance_flags` that
     keep the SDK on multipart with zstd;
   - `POST /runs/multipart` (zstd and uncompressed), `POST /runs/batch`,
     `POST /runs`, `PATCH /runs/{run_id}`; `POST /runs` returns 409 when the
     run already exists, and batch endpoints drop duplicate creates and
     succeed;
   - the management and read endpoints the SDK uses for projects (sessions),
     feedback, datasets and examples, `evaluate()` experiments and annotation
     queues;
   - the LangSmith OTel path `/langsmith/otel/v1/traces`.
2. **OTLP traces** over HTTP (protobuf and JSON, gzip) at `/v1/traces` and over
   gRPC (`TraceService/Export`):
   - each span maps to one run event with deterministic ids derived from the
     OTel trace and span ids;
   - `gen_ai.*`, OpenInference, `langsmith.*`, `langfuse.*` and `traceloop.*`
     attributes are normalized by versioned, data-driven mapping rules, with
     explicit OpenInference attributes winning over inferred ones;
   - the raw attribute map is always kept;
   - rejected spans are reported via partial success; overload returns
     `UNAVAILABLE` with `RetryInfo` (gRPC) or 429/503 with `Retry-After` (HTTP).

orrery's own API (`/api/v1`) is separate, designed for the UI and documented
with OpenAPI. The LangSmith surface is a set of thin adapters onto the same
internal services.

**The contract is the real SDK.** The `langsmith` and OpenTelemetry SDK
versions used by the end-to-end tests are pinned in `python/uv.lock`; an SDK
upgrade is an explicit change that must pass those tests ([ADR 0008](0008-testing-with-real-containers-and-openrouter.md)).

## Consequences

- LangSmith users can adopt orrery without code changes; OTel users can point
  any exporter or Collector at it.
- LangSmith's two-phase writes and OTel's completed spans fit one event model,
  and both keep working for long-running runs later.
- orrery follows a third party's wire format that is defined by SDK source, not
  a public specification, and evolves with SDK releases. Pinned versions,
  end-to-end tests and a compatibility list in the architecture document manage
  this risk; newer SDK endpoints are added as they appear.
- Two decoders must produce identical events for equivalent input, which is
  tested with fixtures captured from the real SDKs.
- Semantic-convention churn is absorbed by updating mapping rules rather than
  code; old rules stay available so archived raw requests replay identically.
- The LangSmith run filter DSL used by `POST /runs/query` has to be parsed (the
  supported subset is an open question in the architecture document).

## Alternatives considered

- **OTLP only**, relying on the LangSmith SDK's OTel mode. Rejected: the SDK's
  default mode is its own wire format, and datasets, feedback and `evaluate()`
  use the REST API regardless of tracing mode.
- **LangSmith wire format only.** Rejected: it excludes the OTel ecosystem
  (OpenInference instrumentations, GenAI instrumentations, Collectors).
- **orrery's own SDK and protocol first.** Rejected for v1: it gives users a
  reason not to try orrery. A thin OTel-based SDK (for heartbeats and live
  spans) is planned later and will use OTLP plus orrery event kinds.
- **Langfuse's ingestion API.** Rejected: deprecated upstream in favor of
  OTLP, which orrery already accepts.
- **Mounting the LangSmith surface at the root or at `/api/v1`.** Rejected:
  root paths such as `/datasets` collide with UI routes, `/api/v1` is orrery's
  own API, and a named prefix keeps the compatibility layer explicit and
  separately routable.
