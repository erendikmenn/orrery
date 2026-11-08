# 0006. Payload offload and a raw event archive

- **Status:** Accepted; amended by [0034](0034-personal-data-redaction-and-erasure.md):
  archived bytes may be replaced by its offline scrub
- **Date:** 2026-10-27

## Context

- **Payloads dominate.** In LangSmith most bytes are run inputs and outputs;
  payloads over 1 MB are common and some reach hundreds of MB. Braintrust
  reports typical spans around 50 KB and p90 spans of tens of MB.
- **ClickHouse suffers from large rows.** Langfuse saw parts stall near the
  150 GiB merge limit "because individual rows were too large", and point
  lookups read whole granules. LangSmith's self-hosting guidance says payloads
  must not go into ClickHouse; Langfuse v4 keeps a truncated `events_core`
  projection for lists and charts; SmithDB fetches large fields only when a
  query projects them.
- **The trace store is not final.** [ADR 0003](0003-clickhouse-with-an-event-model.md) picks ClickHouse now and keeps a
  custom Rust + S3 engine as the long-term path. The research report's key
  risk mitigation is to write the raw event log to object storage from day one,
  so any engine can be (re)built by replay. Langfuse also persists every
  ingested event to S3 before processing, for recoverability.
- **Normalization will have bugs and will change.** Semantic conventions churn
  ([ADR 0005](0005-langsmith-sdk-compatibility-and-otlp-ingest.md)); a mapping bug discovered later should be fixable for past data.
- **Object storage pricing punishes small writes:** one PUT per SDK request at
  10,000 requests per second would cost on the order of $130,000 per month,
  while a few batched flushes per second per node cost tens of dollars.

## Decision

All blobs go through the `BlobStore` interface (`orrery-blob`, on
`object_store`: the local filesystem now, S3 later).

**Payload offload**

- At ingest, each payload field (`inputs`, `outputs`, `events`, `extra`,
  `error`) whose serialized size exceeds **64 KiB** is written to the blob store
  under a workspace- and date-partitioned key. The ClickHouse event row keeps a
  pointer, the size, a BLAKE3 hash and a truncated preview (default 8 KiB, cut
  on a UTF-8 boundary, with JSON unicode escapes normalized so search works).
  Smaller fields are stored inline in full.
- Attachments (LangSmith multipart attachment parts) always go to the blob
  store. Example payloads over the threshold are offloaded the same way.
- Lists, search results and trace skeletons carry previews only; the API
  fetches full values on demand.

**Raw event archive**

- Every raw ingested request (LangSmith JSON or multipart body, OTLP protobuf
  or JSON) is appended to the archive **before it is acknowledged**, in
  zstd-compressed segment objects under
  `archive/v1/{workspace_id}/{date}/{hour}/`. A segment is a sequence of
  length-prefixed records: a JSON envelope (format version, `request_id`,
  receive time, workspace, protocol, content type and encoding, the `seq` block
  assigned to the request) followed by the body bytes exactly as received.
  Credentials are stripped and never archived.
- Ingest uses a **group commit**: requests are batched for up to 250 ms or
  8 MiB; one archive segment and one ClickHouse insert are written per batch;
  each request is acknowledged only after both succeeded.
- `orrery replay` (planned) feeds archived records through the current
  normalization and storage code. Because the envelope carries `request_id` and
  `seq`, replay produces the same event ids and ordering as the original
  ingest.
- The archive is subject to the same retention and deletion rules as the trace
  store; per-workspace prefixes make deleting a tenant's archive possible.

## Consequences

- ClickHouse rows stay small, merges stay healthy, and list queries never read
  megabytes of payload.
- ClickHouse becomes a rebuildable projection: schema migrations, mapping-bug
  fixes and the move to another engine all reuse the replay path.
- The exact bytes a client sent are available when debugging ingest issues.
- Storage grows: the archive roughly duplicates what the trace store holds
  (compressed, on cheap object storage).
- Acknowledgement latency includes the group-commit wait (up to about 250 ms
  plus write time). The SDKs send from background threads, so applications do
  not wait on it.
- Full-text search covers only the preview of an offloaded field.
- Deleting a run's data touches three places: ClickHouse, payload blobs and
  archive segments.
- Retried requests are archived twice under different request ids; their
  events merge idempotently but inflate event counts.
- Per-workspace segments create many small objects in a multi-tenant
  deployment; shared segments with an index may be needed later (open question
  in the architecture document).

## Alternatives considered

- **Keep payloads inline in ClickHouse.** Rejected: large rows degrade merges
  and point lookups, and LangSmith's own guidance is to keep payloads out.
- **Use a log (Kafka or a Kafka-compatible service) as the durable event
  record.** Rejected for v1: a broker in every installation, and the
  report's recommended default is queue-less object storage. A Kafka-compatible
  log remains an option if many independent consumers appear.
- **One object per ingest request.** Rejected: object-store request costs and
  latency (see Context).
- **Archive normalized events instead of raw requests.** Rejected: a
  normalization bug would be baked into the archive; raw bytes can always be
  normalized again.
- **Content-addressed (deduplicated) payload storage now.** Deferred: agent
  traces repeat system prompts and chat histories, so the savings could be
  large, but no reviewed system documents doing this, and it complicates
  retention through reference tracking. The BLAKE3 hash is recorded from day
  one so it can be introduced later.
- **Presigned direct uploads for attachments.** Deferred: useful at scale so
  bytes bypass ingest nodes, but the LangSmith SDK sends attachments inline in
  multipart requests, which must be supported first.
