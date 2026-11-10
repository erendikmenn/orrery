# 0010. Checked-in contracts for the LangSmith surface, the data model and the API

- **Status:** Accepted; amended by [0035](0035-late-work-around-deleted-dependencies.md)
- **Date:** 2026-10-27

## Context

Several agents implement orrery in parallel: LangSmith-compatible ingest, OTLP
ingest, storage, the API, the eval worker and the UI. They need the same
answers to the same questions before any of them writes code: which LangSmith
endpoints and fields matter and how the SDK behaves at the edges (409, 404,
null fields, compression), how a run's identity and merged state are defined,
and what orrery's own API looks like.

[docs/architecture.md](../architecture.md) left several of these open (the
OTel-to-run id mapping, updates for unknown runs, clock skew, newer SDK paths)
and planned a code-first OpenAPI document generated from the Rust handlers,
which do not exist yet. The LangSmith wire format is defined only by SDK
source ([ADR 0005](0005-langsmith-sdk-compatibility-and-otlp-ingest.md)).

## Decision

Three checked-in documents are the contracts that implementations build and
test against:

1. **[docs/contracts/langsmith-compat.md](../contracts/langsmith-compat.md)**:
   every endpoint, header, field, status code and behavior the `langsmith`
   Python (0.14.13) and JS (0.11.2) SDKs rely on, with P0/P1/P2 priorities,
   read from SDK source and confirmed by recording both SDKs on the wire.
   Decisions made there: the API is mounted at `/langsmith` (path prefixes
   verified for both SDKs); the exact `/info` response, including
   `dataset_examples_multipart_enabled: true` (the JS SDK cannot create
   examples without it) and a `version` of `0.15.0` (≥ 0.8.10 enables
   batched feedback, < 0.16.0 keeps the SDKs off the v2 SmithDB endpoints);
   never 404 or 409 from batch ingest.
2. **[docs/contracts/data-model.md](../contracts/data-model.md)**: the
   canonical run model with its LangSmith and OTLP source mappings, identity,
   merge semantics, payload offload and archive formats, tokens and cost,
   feedback, datasets and experiments. The ClickHouse migrations
   (`crates/orrery-storage/migrations/`) and Postgres migrations
   (`crates/orrery-meta/migrations/`) implement it, and their integration
   tests check its rules against real servers. Decisions made there:
   - OTel ids map to run ids as `run_id = span_id ‖ trace_id[8..16]` and
     back as `span_id = run_id[0..8]`, so LangSmith root runs exported by
     the SDK's OTel mode collapse with their LangSmith-mode counterparts.
   - Run identity is taken from each event (no lookup on the hot path);
     only identity-less `PATCH /runs/{id}` requests are resolved from
     storage, and an unknown run is a 404.
   - The ordering key is clamped: `event_time = min(producer time,
     receive time + 5 minutes)`.
   - `run_events` is sorted by `(workspace_id, trace_id, …)`, so trace loads
     and run detail merge on read from one key range (`trace_runs` view);
     `runs` keeps payload previews only (`runs_merged` view); both views are
     parameterized by workspace.
   - Feedback is keyed by `(workspace_id, run_id, id)` with a nullable
     `project_id`, because feedback can arrive before its run.
   - All Postgres migrations, including the job queue's tables, form one
     sqlx sequence in `orrery-meta`; `orrery-queue` owns the queue logic.
3. **[api/openapi.yaml](../../api/openapi.yaml)**: orrery's own API under
   `/api/v1`, written by hand (contract first). `just lint` validates it
   against the OpenAPI 3.1 schema and orrery's contract rules
   (`python/tools/lint_openapi.py`, on `openapi-spec-validator`). The Rust
   handlers implement it; UI types are generated from it.

A change to any contract is made deliberately, in the same change as the
implementation and tests that depend on it.

The Postgres driver uses rustls with the platform's root certificates
(`sqlx` feature `tls-rustls-ring-native-roots`) instead of the bundled
Mozilla roots, which would add `webpki-roots` (CDLA-Permissive-2.0), a license
[ADR 0009](0009-dependency-license-policy-and-private-first-repo.md) does not
allow by default.

## Consequences

- Parallel work starts from the same answers; reviews compare code against a
  written contract instead of an agent's reading of SDK source.
- The OpenAPI document can drift from the handlers once they exist. When the
  API is implemented, a test must compare the served routes and schemas with
  the checked-in document (or generate the document from code and diff it).
- The LangSmith contract is tied to the SDK versions it was read from; an SDK
  upgrade means re-reading the changed client code and re-running the
  end-to-end tests, then updating the contract.
- Hybrid-mode LangSmith tracing (both protocols to orrery) still duplicates
  non-root runs; the mapping cannot recover the 8 bytes an OTel span id drops.

## Alternatives considered

- **Code-first OpenAPI generated from the handlers** (for example with
  utoipa), as the architecture document planned. Deferred: there are no
  handlers yet, and the UI and worker need the contract now. Generating from
  code and diffing against the checked-in document remains the plan for
  keeping them in sync.
- **Redocly CLI for linting the OpenAPI document.** Rejected: its npm package
  bundles `glob` under BlueOak-1.0.0, a license outside ADR 0009's allowlist.
- **The OTel mapping `run_id = trace_id[0..8] ‖ span_id`** (the architecture
  sketch). Rejected: it never reproduces a LangSmith run id, not even for
  roots.
- **Resolving every event's identity from storage.** Rejected: a read per
  event on the ingest path, for a case the SDKs never produce (batched
  operations always carry their identity).
