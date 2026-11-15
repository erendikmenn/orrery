# LangSmith compatibility contract

> **Status:** contract for v1, 2026-10-27. Implementation agents build the
> `/langsmith` surface against this document; the end-to-end tests that drive
> the real SDKs are the final arbiter ([ADR 0005](../adr/0005-langsmith-sdk-compatibility-and-otlp-ingest.md),
> [ADR 0008](../adr/0008-testing-with-real-containers-and-openrouter.md)).
> The internal model these endpoints write into is in
> [data-model.md](data-model.md).

## 0. Sources and how this was established

Everything below was read from SDK source, not from LangSmith documentation,
and the tracing, dataset and `evaluate()` paths were then observed on the wire.

| SDK | Version | Source read |
| --- | --- | --- |
| Python `langsmith` | **0.14.13** (latest on PyPI, 2026-10-27) | the PyPI wheel; cross-checked with `langchain-ai/langsmith-sdk` at `290f06a` (tag `v0.14.9`) |
| JS `langsmith` | **0.11.2** (latest on npm) | the npm package (`lib/*.js`) |

Citations use `file › function` relative to the Python package root
(`langsmith/`) or the JS package root (`langsmith/lib/`). Line numbers are not
cited because they change between releases.

**Wire observation.** Both SDKs were run unchanged (`@traceable` /
`traceable`, a nested chain + llm run with `usage_metadata`, `create_dataset`,
`create_examples`, `evaluate()` with one evaluator) against a recording stub
server with `LANGSMITH_ENDPOINT=http://127.0.0.1:<port>/langsmith`. Every
request path, header name, content encoding and multipart part name quoted in
this document was seen in those recordings. The stub answered `/info` with the
response in [section 3](#3-server-info-get-info).

**Priorities.**

- **P0** tracing: what `@traceable`, `RunTree`, the SDK wrappers and the
  background batcher need. Without it nothing works.
- **P1** feedback and its configs, annotation queues, projects, datasets and examples, and the complete
  `evaluate()` / `aevaluate()` flow, including reading runs back.
- **P2** nice to have: everything else the SDKs can call. A P2 endpoint that
  is not implemented returns **501** with a JSON `detail` (never 404, see
  [section 2.4](#24-status-codes-the-sdks-rely-on)).

## 1. Mount point

**Decision: the compatibility API is mounted at `/langsmith`.** Users set

```sh
LANGSMITH_ENDPOINT=http://127.0.0.1:8484/langsmith
```

**Verified: `LANGSMITH_ENDPOINT` may contain a path prefix.**

- Python: `utils.get_api_url` only strips whitespace, quotes and a trailing
  `/`. Every request goes through `client.py › _construct_url(api_url,
  pathname)`, which concatenates the URL's path segments with the request
  path. The only rewrite is for request paths that themselves start with
  `api` (an endpoint ending in `/api` or `/api/v1` loses that suffix), which
  no endpoint in this contract uses.
- JS: `client.js › _getResponse` and every other call build
  `` `${this.apiUrl}${path}` `` after stripping one trailing `/`.
- "Platform" paths: `client.py › _dataset_examples_path` / `_platform_path`
  and `client.js › _getPlatformEndpointPath` produce `/v1/platform/...`
  unless the endpoint already ends in `/v1`, so with the prefix above they
  land on `/langsmith/v1/platform/...`.
- The LangSmith OTel exporter (`_internal/otel/_otel_client.py ›
  get_otlp_tracer_provider`) appends `/otel/v1/traces` to the endpoint, giving
  `/langsmith/otel/v1/traces`.
- The generated v2 client (`client.py › _get_openapi_base_url`) strips only
  `/api/v1` or `/api`, so it would target `/langsmith/v2/...` (P2, not used
  by default; see [section 3](#3-server-info-get-info)).
- Observed: with the prefixed endpoint the Python and JS SDKs sent every
  request under `/langsmith/...` (`/info`, `/runs/multipart`, `/sessions`,
  `/datasets`, `/examples`, `/v1/platform/datasets/{id}/examples`).

Nothing orrery-specific is added under `/langsmith` except the download
route of the attachment URLs it returns ([7.3](#73-attachment-urls));
orrery's own API is `/api/v1` ([api/openapi.yaml](../../api/openapi.yaml)).
Signed attachment downloads are mounted by `all`, `api` and `ingest` only
when the process has a signing key. The `worker` role never mounts the route,
even with an explicitly configured key; its LangSmith fallback returns 501.
Native feedback creation is 201; LangSmith feedback creation is 200 with the
stored feedback. The LangSmith feedback DELETE response is exactly 200 `{}`,
and dataset DELETE is exactly 204 with no body.

**Links printed by the SDK.** `utils.get_host_url` turns a localhost
endpoint into `http://localhost` and builds UI links such as
`/o/{tenant_id}/datasets/{dataset_id}/compare?selectedSessions={id}` from it.
They will not resolve on port 8484. P2: serve redirects for these paths from
the UI, and document `LANGSMITH_WEB_URL`.

## 2. Requests, authentication and errors

### 2.1 Headers the SDKs send

| Header | Sent by | Meaning for orrery |
| --- | --- | --- |
| `x-api-key` | both (`client.py › _compute_headers`, `client.js` default headers) | Workspace-scoped orrery API key. Required unless local mode allows anonymous access ([architecture section 7](../architecture.md#7-tenancy-and-auth)). The values `undefined`, `null` and empty mean no key: JS 0.11.2 sends the literal string `undefined` on its batch requests when no key is configured (`client.js › drainAutoBatchQueue` rebuilds the destination from a `url|key|workspace` string), observed against local mode. |
| `X-Tenant-Id` / `x-tenant-id` | both, when `LANGSMITH_WORKSPACE_ID` (or `workspace_id`) is set | Workspace id. If present it must equal the key's workspace, else **403**. In local mode it selects the workspace. |
| `Authorization: Bearer …`, `X-Service-Key`, `Cookie` | Python only for OAuth profiles and service auth (`_apply_auth_overrides`) | Not supported in v1: a request that carries one of them and no `x-api-key` is answered with **401** (with an `x-api-key`, they are ignored). Exception: `/langsmith/otel/v1/traces` is OTLP ingest and accepts `Authorization: Bearer <orrery key>` like `/v1/traces`. |
| `User-Agent` | `langsmith-py/<version>-httpx2`, `langsmith-js/<version>` | Logged; never used for behavior. |
| `Accept: application/json` | both | |
| `Content-Type` | `application/json`, or `multipart/form-data; boundary=…` | |
| `Content-Encoding` | `zstd` (Python, see 4.4), `gzip` (JS, see 4.4) | Must be decoded. |
| `X-Pre-Compressed-Size`, `X-Post-Compressed-Size` | Python with zstd | Informational; may be logged. |
| `Transfer-Encoding: chunked` | JS multipart streaming | Must be accepted (no `Content-Length`). |

The application-level distributed-tracing headers `langsmith-trace` and
`baggage` are **never sent to the server**; see
[section 4.8](#48-distributed-tracing-headers).

Local HTTP admission follows [architecture section 7](../architecture.md#7-tenancy-and-auth):
the actual Host/authority must match the configured listener or public authority.
A supplied Origin must match a configured UI origin or explicit allowlist;
`null` and other origins receive 403 before body processing, including multipart
and preflight requests and requests with API keys. Native requests without
Origin remain supported. Forwarded headers confer no authority.

### 2.2 Authentication

Job keys cannot read tenant data through any LangSmith read endpoint: these
requests return 403, including run detail and run queries. Their named-resource
read grants apply only to the explicitly granted native API endpoints.

- An invalid, revoked or expired key: **401** `{"detail": "..."}`.
- A key for workspace A with `X-Tenant-Id` B: **403**. An `X-Tenant-Id`
  that is not a UUID is 403 as well, never 400 or 404. In local mode,
  `X-Tenant-Id` must name a workspace of the default organization (403
  otherwise).
- Postgres unreachable while authenticating: **503** with `Retry-After`
  (the SDKs retry), never 401.
- `GET /info` is unauthenticated (the SDK reads it before anything else and
  falls back to defaults on failure, so it must not fail on auth).

### 2.3 Error body

FastAPI-style JSON, which both SDKs include verbatim in their exception
messages: `{"detail": "<human-readable message>"}`. Never include secrets or
request bodies in `detail`.

### 2.4 Status codes the SDKs rely on

| Status | Python (`client.py › request_with_retries`, `_default_retry_config`) | JS (`utils/async_caller.js`, `utils/error.js`) | orrery rule |
| --- | --- | --- | --- |
| 2xx | success; bodies of run/feedback writes are not read | same | Writes of runs: **202** `{}`. Creates of sessions/datasets/examples return the created object (**200**). |
| 404 | `LangSmithNotFoundError`; on `/runs/multipart` the client **permanently disables multipart** and falls back to `/runs/batch` (`_multipart_ingest_ops`; JS `drainAutoBatchQueue`) | same fallback | **Never return 404 from `/runs/multipart`** (not for unknown projects, not for unknown runs). Unimplemented endpoints return **501**, not 404. 404 only for a missing resource addressed by id. |
| 409 | `LangSmithConflictError`; ignored on `POST /runs`, `/runs/batch` and `/runs/multipart` (treated as success!) | raised on non-batch `POST /runs` | `POST /runs` for an existing run: **409**. `POST /sessions` with a taken name (no `upsert`): **409** (`evaluate()` relies on it, see [section 8](#8-evaluate-and-aevaluate)). **Never 409 for `/runs/batch` or `/runs/multipart`**: the SDK would drop the whole batch silently; drop duplicate creates and return 202. |
| 408, 425, 429, 500, 502, 503, 504 | retried (urllib3 `Retry(total=3, backoff_factor=0.5, respect_retry_after_header=True)`; multipart/batch up to 3 attempts) | retried (p-retry, 6 attempts) | Backpressure: **429** or **503** with `Retry-After` (seconds). Never on `GET /info` ([section 3](#3-server-info-get-info)). 429 when the ingest memory budget has no room for a request within `ORRERY_INGEST_BUFFER_WAIT_MS` ([architecture 5.1](../architecture.md#51-langsmith-sdk-ingest)); 503 when a store is unavailable or shutting down, or has not confirmed a request's writes within 30 seconds. |
| 413 | not retried; logged | not retried | Request (or decompressed body) too large, too many operations (`ORRERY_INGEST_MAX_OPERATIONS`) or parts, or more memory once decoded than the ingest budget. |
| 422 | not retried; logged | on `/runs/multipart`, JS assumes the host rejected chunked uploads: it sets `multipartStreamingDisabled` for the life of the client (which also ends gzip, applied only to streamed bodies) and retries **once with a buffered body** (`client.js › _sendMultipartRequest`) | Only for a body that cannot be read at all (a broken multipart envelope, a corrupt compression stream, a zstd frame that asks for a window over 8 MiB, a `Content-Encoding` other than `gzip`, `zstd` or `identity`, a body that is not JSON). Never for chunked transfer encoding, never for one bad operation in a batch ([2.5](#25-validation-and-json-decoding)). |
| 400 | `LangSmithError`, not retried | not retried | A request that parses but is invalid as a whole (an empty batch, a batch body that is not `{"post": [...], "patch": [...]}`, a multipart request without a boundary). Used instead of 422 on batch endpoints so JS keeps streaming. |
| 401 / 403 | `LangSmithAuthError` / `LangSmithError`; 403 with `{"error": "org_scoped_key_requires_workspace"}` gets a special message | same | See 2.2. |

### 2.5 Validation and JSON decoding

**Operations are validated one at a time.** In `/runs/batch` and
`/runs/multipart`, an operation that fails validation (a `dotted_order` that
contradicts `id`/`trace_id`/`parent_run_id` (4.3), an unknown `session_id`
(4.7), a field part without its main part, a `start_time` outside the
accepted window ([data-model.md 3.1](data-model.md#31-run-identity)), a field
of the wrong JSON type) is **dropped, logged with its run id and counted**
(`orrery_ingest_rejected_operations_total{reason}`); every other operation and
feedback part of the request is accepted and the response is 202. A request
logs one warning for all its drops (their number per reason and the first
10, with run id, reason and invalid field), so the client cannot choose how
many lines it writes; each drop is logged at `debug` level. One bad
string must not drop up to `size_limit` runs of unrelated traces, and a 422
would also switch JS to buffered uploads for good (2.4). The request fails as
a whole only for an unreadable body (422) or a server error (5xx). The
single-operation endpoints (`POST /runs`, `PATCH /runs/{id}`, `POST
/feedback`) return 422 for an invalid operation.

**JSON decoding is lenient where the SDKs produce invalid Unicode:**

- **Lone surrogates.** JS's `JSON.stringify` writes a lone UTF-16 surrogate
  as an escape (`JSON.stringify({t: "😀".slice(0, 1)})` gives
  `{"t":"\ud83d"}`), which happens whenever a string is cut by UTF-16 index.
  Strict decoders reject it (serde_json 1.0.154: "unexpected end of hex
  escape"). orrery decodes an unpaired `\uD800`–`\uDFFF` escape as U+FFFD
  and keeps the rest of the value.
- **NUL.** `\u0000` is valid JSON (Python serializes a NUL character as
  `"x\u0000y"`, common in PDF and OCR text). Run payloads keep it (ClickHouse
  strings hold any byte; canonical JSON writes it as `\u0000`). Example
  inputs and outputs are stored as JSON text, not `jsonb`, so they keep it
  too; in the Postgres `jsonb` columns (example metadata, project `extra`,
  dataset metadata) and in descriptions (of datasets and projects), which
  reject `\u0000`, NUL is replaced by U+FFFD
  ([data-model.md 12](data-model.md#12-postgres-schema)), and a query
  value holding one (`%00`) is read with U+FFFD in its place, so it
  filters as the stored values were written. Names refuse it.
- Invalid UTF-8 bytes in a JSON part are decoded as U+FFFD as well; a part
  that is not JSON at all invalidates its operation (dropped as above).
- **Nesting.** Values nest up to 1,000 levels of arrays and objects
  (serde_json's own limit of 128 is too low: Python's `orjson` writes up to
  254 levels, JS's `JSON.stringify` any number, and agent state, ASTs and
  JSON schemas get deep). A part or operation nested deeper invalidates its
  operation (dropped and counted as `json_too_deep`; 422 naming the limit
  on the single-operation endpoints). LangSmith's own server parses with
  `orjson`, which refuses 1,024 levels. Reads return stored values whole.

## 3. Server info: `GET /info`

**P0.** Read once per client (`client.py › Client.info`, `client.js ›
_ensureServerInfo`) and cached; it steers batching, compression, feedback
batching and the dataset endpoints.

**A failed `/info` is cached forever by Python:** `Client.info` sets
`self._info = LangSmithInfo()` (all defaults, no `instance_flags`) on any
exception and never fetches again; JS fetches again after a failure. A
Python client created while orrery is starting, restarting or shedding load
would then use the legacy JSON example endpoints for its whole life (7.2).
So `GET /info` needs no authentication (2.2), is never subject to
backpressure (never 429 or 503), depends on no database (it is answered as
soon as the process listens), and is served by every role. orrery returns
exactly:

```json
{
  "version": "0.15.0",
  "license_expiration_time": null,
  "batch_ingest_config": {
    "use_multipart_endpoint": true,
    "size_limit": 100,
    "size_limit_bytes": 20971520,
    "scale_up_nthreads_limit": 16,
    "scale_up_qsize_trigger": 1000,
    "scale_down_nempty_trigger": 4
  },
  "instance_flags": {
    "zstd_compression_enabled": true,
    "gzip_body_enabled": true,
    "dataset_examples_multipart_enabled": true,
    "examples_multipart_enabled": false,
    "ch_query_enabled": true,
    "sdb_query_enabled": false
  },
  "orrery": {"version": "<orrery version>"}
}
```

Why each value (sources):

- `version` is the LangSmith server API level orrery emulates. It must parse
  as a PEP 440 version and be **≥ 0.8.10**, or Python never batches feedback
  into multipart (`client.py › create_feedback`, `is_version_greater_or_equal`),
  and **< 0.16.0**, so the SDKs warn that the v2 (SmithDB) resources
  (`client.runs`, `client.threads`, … guarded by `_check_backend_version`,
  JS `_checkStainlessVersion`) are not supported. An empty or missing version
  disables feedback batching.
- `batch_ingest_config` must contain **every** key above:
  `_internal/_background_thread.py › tracing_control_thread_func` indexes
  `size_limit`, `scale_up_nthreads_limit` and `scale_up_qsize_trigger`
  directly when the object is present (a missing key kills the tracing
  thread). `size_limit` is the maximum number of operations per batch;
  `size_limit_bytes` caps a request body before compression (the Python
  `_batch_ingest_run_ops` chunks `/runs/batch` bodies by it, and the zstd
  frame is flushed when its uncompressed size reaches it).
  `use_multipart_endpoint: false` would force `/runs/batch` (and disable
  batched feedback).
- `zstd_compression_enabled: true` makes Python compress multipart bodies with
  zstd (`tracing_control_thread_func`; zstandard is a hard dependency of the
  wheel). Compression is skipped with `LANGSMITH_DISABLE_RUN_COMPRESSION` or
  in OTel/hybrid modes.
- `gzip_body_enabled: true` makes JS gzip its streamed multipart bodies
  (`client.js › drainAutoBatchQueue`).
- `dataset_examples_multipart_enabled: true` is **required by the JS SDK**:
  `createExample(s)` throws without it (`client.js ›
  _uploadExamplesMultipart`). With it, Python also creates and updates
  examples through the multipart endpoints ([section 7](#7-datasets-and-examples-p1)).
- `examples_multipart_enabled: false`: the cross-dataset upsert endpoint
  `POST /v1/platform/examples/multipart` (`upsert_examples_multipart`) is P2.
- `ch_query_enabled: true`, `sdb_query_enabled: false` keep both SDKs on the
  classic read endpoints (`/runs/query`, `/runs/{id}`, `/datasets/{id}/runs`).
  `QueryBackend.SMITHDB_ONLY` would switch them to `/v2/...` endpoints
  (`_internal/_v2_migration_utils.py › get_query_backend`).
- Extra keys (`orrery`) are ignored by both SDKs (pydantic's default
  `extra="ignore"`).

`GET /settings` (`client.py › _get_settings`) is used only by prompt-hub
functions: P2.

## 4. Tracing (P0)

### 4.1 How the SDKs send runs

- `@traceable`, `trace()`, the wrappers (`wrap_openai`, …) and LangChain
  callbacks all end in `RunTree.post()` at start and `RunTree.patch()` at end
  (`run_trees.py`), i.e. `Client.create_run` / `Client.update_run`.
- With auto-batching (the default) the client queues operations and a
  background thread sends them (`_internal/_background_thread.py`). An
  operation is batched only if it carries both `trace_id` and `dotted_order`
  (`client.py › _create_run`, `_update_run`); otherwise it is sent alone with
  `POST /runs` or `PATCH /runs/{id}`.
- Batches go to `POST /runs/multipart` unless `/info` says
  `use_multipart_endpoint: false` or a previous multipart call returned 404;
  then to `POST /runs/batch`.
- **Coalescing.** In uncompressed mode, a `post` and a `patch` of the same run
  that sit in the same batch are merged client side into one `post`
  (`_internal/_operations.py › combine_serialized_queue_operations`; JS
  `multipartIngestRuns`): patch fields that are not `null` overwrite the post's
  fields. **In zstd mode Python writes every operation into the compressed
  frame as it happens, so one request routinely contains both `post.{id}` and
  `patch.{id}` for the same run** (observed). A request may therefore contain
  several operations for one run, in any order relative to other runs.
- Sampling (`LANGSMITH_TRACING_SAMPLING_RATE`) happens client side by trace id;
  the server sees only sampled traces. `extra.metadata.ls_tracing_sample_rate`
  records the rate.
- Every run is sent by the process that executes it. A trace can therefore be
  split across processes and arrive in any order (see 4.8).

### 4.2 The run operation (wire fields)

A `post` (create) or `patch` (update) operation is a JSON object. Fields not
listed are ignored (JS sends `child_runs: []`; future SDKs add more).

Timestamp fields accept timezone-less
`YYYY-MM-DDTHH:MM:SS[.digits]` as UTC, alongside RFC 3339 offsets and the
separately specified epoch-millisecond numeric encoding. Surrounding whitespace
is trimmed. Digits finer than microseconds are discarded to the containing
microsecond (floor on the Unix timeline, including pre-epoch instants); output
uses six fractional digits and `Z`. See [the shared timestamp
contract](data-model.md#31-run-identity) for the other parser surfaces.

| Field | Type on the wire | In post | In patch | Notes |
| --- | --- | --- | --- | --- |
| `id` | UUID string | always | always | Run id. UUIDv7 by default (`uuid7_from_datetime(start_time)`), UUIDv4 for evaluator runs; any UUID is valid. |
| `trace_id` | UUID string | batched: always | batched: always | Root run's id ([4.3](#43-dotted_order-and-trace_id)). |
| `dotted_order` | string | batched: always | batched: always | [4.3](#43-dotted_order-and-trace_id). |
| `parent_run_id` | UUID or `null` | children | always (`null` for roots) | |
| `name` | string | always | always (`RunTree.patch`) | |
| `run_type` | string | always | always | `tool`, `chain`, `llm`, `retriever`, `embedding`, `prompt`, `parser`, or any other string. |
| `start_time` | ISO 8601 string (Python `…+00:00`, JS `…Z`) **or** epoch milliseconds number | always | `RunTree.patch`: always | Both encodings must be accepted for every timestamp field. |
| `end_time` | same as above | coalesced/complete runs | **always** (`update_run` defaults it to now) | Observed: JS sends `end_time` as an epoch-milliseconds **number** while sending `start_time` as a string. |
| `session_name` | string or `null` | usually | usually | Project name ([4.7](#47-project-resolution)). |
| `session_id` | UUID or `null` | when the project id is known | present, often `null` | |
| `inputs` | JSON object | always | only if `LANGSMITH_EXCLUDE_INPUTS_ON_PATCH=false` (default `true`, `run_trees.py › _exclude_inputs_on_patch`) | Multipart: separate part. |
| `outputs` | JSON object | `{}` at start | final outputs | Wrappers put token usage in `outputs.usage_metadata`. |
| `error` | string or `null` | | on failure | Error message / traceback. |
| `extra` | JSON object | always | `RunTree.patch`: the current value, `{}` when the caller gave none; see below | `extra.metadata` (user metadata, inherited by children; `usage_metadata` may also appear here), `extra.runtime` (SDK/platform info), `extra.invocation_params`. |
| `events` | JSON array | | full list | `[{name, time, kwargs?}]`; `new_token` events have `kwargs` stripped client side. |
| `tags` | array of strings | always | full list | |
| `serialized` | JSON object | `llm`/`prompt` runs only (`_run_transform`) | | Manifest of the runnable; other run types drop it. |
| `reference_example_id` | UUID | experiment target roots | same | Links the run to a dataset example ([section 8](#8-evaluate-and-aevaluate)). |
| `address` | string (agent LRN) | when `LANGSMITH_AGENT_*` is set and no project is named | | Agent addressing (`_internal/_addressing.py`): P2; v1 stores it in the raw archive, ignores it, and routes the run by `session_*` or to `default`. |
| `attachments` | multipart parts only | | | [4.4](#44-post-runsmultipart). `/runs/batch` drops them with a warning. |

**Null means "not provided".** Patches contain keys with `null` values
(observed: `session_id: null`, `parent_run_id: null` on roots; Python's
non-multipart `update_run` sends `name`, `run_type`, `tags`, … as `null` when
not given). A `null` never clears a stored value.

**An empty `extra` on a patch also means "not provided".** `RunTree.extra`
holds only what the caller gave it. The Python SDK adds `extra.runtime` and its
environment metadata (`revision_id`, `LANGSMITH_*`) to a copy for the post, and
`update_run` adds them only to a non-empty `extra`, so a `RunTree` without
metadata posts a populated `extra` and patches `extra: {}`. orrery ignores that
`{}`: the request is accepted, and the event provides no `extra`, no `metadata`
map and no field derived from them. A caller's own Python `update_run(extra={})`
therefore changes nothing. On a post, `{}` stays a value. To clear over raw
HTTP, send `extra: {"metadata": {}}`. Both SDKs add `runtime` and their
environment metadata to that value, so through an SDK it removes the caller's
keys and stores the stamp.

Any other object or array (`extra`, `outputs`, `tags`, `events`) is **replaced
as a whole**, never deep-merged: a client that changes one resends it whole.

Two SDK paths lose data this rule cannot recover:

- When a post and its patch share a batch, the SDK combines them client-side
  and the patch's `extra` replaces the post's, `{}` included. A `RunTree`
  without metadata therefore stores `{}` when they share a batch and the
  stamped value when they do not.
- JS `updateRun` without `extra` on the batched path, like Python
  `batch_ingest_runs` / `multipart_ingest` update dicts without it, sends a
  stamped `{runtime, metadata}`. That is a non-empty value, so it replaces the
  stored one: the caller's keys leave `extra` and the `metadata` map, while
  `thread_id`, `model` and `provider` keep their values because nulls never
  overwrite.

Merge semantics: [data-model.md section 5](data-model.md#5-merge-semantics).

**Token usage** reaches the server as data, not as dedicated fields:
`outputs.usage_metadata` and/or `extra.metadata.usage_metadata`
(`{input_tokens, output_tokens, total_tokens, input_token_details,
output_token_details, input_cost?, output_cost?, total_cost?}`;
`schemas.py › UsageMetadata`), the legacy LangChain
`outputs.llm_output.token_usage`, model and provider in
`extra.metadata.ls_model_name` / `ls_provider`, and first-token time in a
`new_token` event. Observed: a parent `chain` that returns its child LLM's
output dict carries the same `usage_metadata`, so totals must only count
model runs ([data-model.md section 9](data-model.md#9-tokens-and-cost)).

### 4.3 `dotted_order` and `trace_id`

Defined by `run_trees.py › _create_current_dotted_order`,
`RunTree.ensure_dotted_order`, `_parse_dotted_order`, `RunTree.infer_defaults`:

- A segment is the run's start time formatted `%Y%m%dT%H%M%S%fZ` (UTC,
  6 fractional digits) immediately followed by the run id (36-character UUID),
  e.g. `20261027T174424932410Z01a17e76-9c64-738e-9cc4-e33934b7a2de`.
- A run's `dotted_order` is its parent's `dotted_order`, a `.`, and its own
  segment. A root has one segment.
- Consequences orrery validates on every batched operation (a violating
  operation is dropped and logged with its run id, [2.5](#25-validation-and-json-decoding);
  **422** for `POST /runs`): the last segment's id equals `id`; the first
  segment's id equals `trace_id`; with two or more segments, the
  second-to-last segment's id equals `parent_run_id` when that is not `null`;
  every segment parses.
- The last segment's timestamp is the run's start time. orrery uses it as the
  run's identity start time ([data-model.md section 3](data-model.md#3-identity));
  it may differ from the `start_time` field below millisecond precision in
  the JS SDK, which builds microseconds from a counter.
- `trace_id` of a root is its own id (`infer_defaults`: `trace_id =
  id` unless given); children inherit the parent's. Batched operations always
  carry both fields.
- Child start times are clamped to be ≥ the parent's (`RunTree.create_child`),
  so lexicographic order of `dotted_order` is execution order within a trace.
- `trace_id` / `dotted_order` are also how the SDK samples (`_filter_for_sampling`)
  and orders its queue (`TracingQueueItem` priority = `dotted_order`).

### 4.4 `POST /runs/multipart`

**P0.** `client.py › _send_multipart_req`, `_send_compressed_multipart_req`,
`_internal/_operations.py › serialized_run_operation_to_multipart_parts_and_context`,
`serialized_feedback_operation_to_multipart_parts_and_context`,
`_internal/_multipart.py`; JS `client.js › multipartIngestRuns`,
`_sendMultipartRequest`, `_createMultipartStream`.

Body: `multipart/form-data`. Part names (the `name` of each
`Content-Disposition: form-data; name="…"`):

| Part name | Content | Notes |
| --- | --- | --- |
| `post.{run_id}` | JSON: the operation without `inputs`, `outputs`, `events`, `extra`, `error`, `serialized`, `attachments` | Required for every `post` in the request. |
| `patch.{run_id}` | same for a `patch` | Required for every `patch`. |
| `post.{run_id}.{field}` / `patch.{run_id}.{field}` | JSON value of `field` ∈ `inputs`, `outputs`, `events`, `extra`, `error`, `serialized` | `error` is a JSON string. A field part without its main part is dropped and logged ([2.5](#25-validation-and-json-decoding)). |
| `attachment.{run_id}.{name}` | raw bytes | `name` never contains `.` (the SDKs refuse). Belongs to the run, not to an operation; P1 (stored in the blob store, [data-model.md section 8](data-model.md#8-payloads-offload-and-archive)). |
| `feedback.{feedback_id}` | JSON feedback ([section 6](#6-feedback-p1)) | Sent in the same batches as runs (observed with `evaluate()`). Must be accepted from P0 on; stored per P1. |

- Part `Content-Type`: `application/json` (Python, with a per-part
  `Content-Length` header for in-memory parts) or `application/json;
  length=<n>` (JS); attachments `<mime>` or `<mime>; length=<n>`. Parse the
  media type before `;`.
- Parts arrive grouped per operation, main part first, but order between
  operations is arbitrary and the same run may appear as both `post` and
  `patch` in one request (4.1). Process all `post` operations of a request
  before its `patch` operations; the merge rule makes the result independent
  of order anyway. A field part belongs to the latest main part of its
  kind and run before it, an attachment to the latest `post` or `patch` of
  its run before it; one without such a main part, or whose main part
  names no start time (neither `dotted_order` nor `start_time`), is dropped
  and counted, and so is a part whose name has no form above. The
  operations of a request are numbered in the order of their main parts:
  the `i`-th gets `event_id` and `seq` `i` ([data model 3.2](data-model.md#32-other-identifiers)).
- An attachment's content type is the part's media type and parameters
  without `length`; `application/octet-stream` when it names none. It is
  streamed to the blob store as it arrives, before the request is
  committed; a request that then fails leaves its attachments unreferenced
  in the blob store (nothing reads them).
- Python (zstd mode) sends `Content-Encoding: zstd` with the zstd frame of the
  whole multipart body (final boundary included); JS may send
  `Content-Encoding: gzip` with `Transfer-Encoding: chunked`. Without
  compression, Python sends `Content-Length` and the plain body.
- Size limits: compressed request ≤ 64 MiB, decompressed body ≤ 256 MiB
  (`ORRERY_INGEST_MAX_BODY_BYTES`, `ORRERY_INGEST_MAX_DECODED_BYTES`), at
  most 100,000 operations (`post`, `patch` and `feedback` parts;
  `ORRERY_INGEST_MAX_OPERATIONS`) and 8 parts per operation of that
  limit, and no more memory once decoded than the whole ingest budget
  ([architecture 5.1](../architecture.md#51-langsmith-sdk-ingest));
  beyond that **413** (never 422, which would end JS streaming). The SDKs
  send at most a few hundred operations per batch. The SDK's own limit is 20 MiB per batch, but a single
  run with large attachments can exceed it. A zstd frame may use a window
  of at most 8 MiB (levels 1 to 19 do). The parser is fed one decoded
  chunk at a time. The bytes before each part's data that are not part data
  (a preamble, the line break and boundary, part headers through their blank
  line) are at most 65,536, however the body is chunked: one byte more makes
  the body unreadable (**422**). An attachment's content type (with its
  parameters) is at most 255 bytes, since it travels in the attachment's
  signed URLs; an attachment part with a longer one is dropped and
  counted (`invalid_part`).
- Response: **202** `{}` once the request is durable and visible
  ([architecture section 5.1](../architecture.md#51-langsmith-sdk-ingest)).
  Duplicate creates are dropped, never 409. Never 404 (2.4).
- Operations are validated one at a time; an invalid one is dropped and
  logged and the rest is accepted ([2.5](#25-validation-and-json-decoding)).
  What is accepted is written all-or-nothing: the archive segment and the
  ClickHouse insert of the request either both succeed (202) or the request
  fails with 5xx, which the SDK retries.

### 4.5 `POST /runs/batch`

**P0** (fallback). `client.py › _batch_ingest_run_ops`,
`_post_batch_ingest_runs`, `batch_ingest_runs`; JS `batchIngestRuns`.

Body: `{"post": [<operation>, …], "patch": [<operation>, …]}` with every field
inline (including `inputs`, `outputs`, `extra`, …). Bodies are chunked by
`size_limit_bytes`. No attachments, no feedback (the SDK sends feedback with
`POST /feedback` instead). Response **202** `{}`; same duplicate, 404 and 409
rules as multipart. Operations are numbered posts first, then patches.

A batched operation without `dotted_order` (the SDKs never batch one; a
hand-written client might) is completed like a single operation (4.6): a
`post` is a root or goes under its parent, a `patch` takes its run's
identity, each from the same request's `post` first (in any order within
the request), then the in-process identity cache, then the trace store;
a `patch` whose run is in none of them is dropped and counted
(`unknown_run`), not answered 404. The same holds for multipart.

### 4.6 `POST /runs` and `PATCH /runs/{run_id}`

**P0.** Used when auto-batching is off (`auto_batch_tracing=False`), for
operations without `trace_id`/`dotted_order` (manual `create_run` /
`update_run`), and by the PyO3 client.

- `POST /runs`: one operation as JSON (`client.py › _create_run_non_batch`;
  JS `createRun`). **202** `{}`; **409** if a start event for this run id
  already exists in the workspace (Python ignores 409; JS surfaces it). If
  `trace_id`/`dotted_order` are absent (a manual `create_run`, which never
  fills them):
  - without `parent_run_id`, the run is a root: `trace_id = id`,
    `dotted_order` = its own segment from `start_time`;
  - with `parent_run_id`, orrery looks up the parent's identity (the lookup
    `PATCH` uses, [data-model.md 3.1](data-model.md#31-run-identity)) and
    places the run in the parent's trace: `trace_id` = the parent's,
    `dotted_order` = the parent's `dotted_order`, `.`, and the run's own
    segment. A non-batched parent was acknowledged before the child was
    sent, so it is normally found; only if the parent is unknown does the
    run start its own trace (`trace_id = id`), keeping `parent_run_id` so the
    trace view shows it under a placeholder.
- `PATCH /runs/{run_id}`: one operation as JSON (`_update_run_non_batch`;
  JS `updateRun`). The path id wins over a body `id`. `end_time` is always
  present from the SDK. **202** `{}`. If the body lacks `trace_id` or
  `dotted_order`, orrery resolves the run's identity from storage; if the run
  is unknown, **404** (the SDK reports it; batched patches never need this
  because they carry their identity). A path id that is not a UUID is
  **422**.
- Both answer an invalid operation with **422** and a `detail` that names
  the invalid field, never its value; also an unknown `session_id` and a
  start time outside the accepted window. A `POST /runs` body is checked
  before the 409: an invalid duplicate is 422.

### 4.7 Project resolution

- Each operation names its project by `session_id` (wins) or `session_name`.
  A **`post`** with neither (and no resolvable `address`) goes to `default`
  (`RunTree.session_name` defaults to `LANGSMITH_PROJECT` or `"default"`).
- A **`patch`** with neither names no project, and must not be read as
  `default`: `Client.update_run` sends `session_id` and `session_name` as
  `null` unless the caller passes them, and batches the patch whenever
  `trace_id` and `dotted_order` are set, so `create_run(...,
  project_name="X")` followed by `update_run(id, trace_id=…,
  dotted_order=…, outputs=…)` would otherwise split the run into a pending
  row in X and a finished row in `default`. Its project is completed from
  the run's stored identity ([data-model.md 3.1](data-model.md#31-run-identity)):
  the same request's `post` of the run, then the in-process identity cache,
  then `run_events` by run id. A run that is still unknown (its `post` is in
  a later request) is deferred: the operation (already archived) is kept
  and resolved again at each group commit for up to 60 s of receive time,
  then written to `default` with a warning and a metric
  (`orrery_ingest_unresolved_project_total`) if the run never appeared.
- An unknown `session_name` creates a tracing project with that name on first
  use (LangSmith behavior; `evaluate()` relies on it for the `evaluators`
  project). An unknown `session_id` is a 422 for `POST /runs`/`PATCH` and
  drops that operation with a logged error for batches (never a 404). An
  empty `session_name` is not provided; one over 1,024 bytes or containing
  NUL (a project name is indexed text) invalidates its operation. Lookups
  of both kinds are cached per process for 60 s; deleting or renaming a
  project forgets it at once in the process that served the request
  (always the ingesting one in the `all` role), and in other processes
  when the change's notification arrives (within milliseconds; within
  60 s if it is missed).
- A `patch` naming a project by name normally trusts the name. The exception
  is deletion: when a project of that name was deleted after the patch's
  `start_time`, orrery reads the run's identity (same request, cache, then
  storage). If it lies in a tombstone of that name, the event keeps that
  identity and no project is created. Otherwise the name resolves as usual. The
  check runs only for runs older than a same-named deletion, so ordinary patches
  add no lookup. Within the 60 s cache window of a missed notification, another
  process may still split such a run.
- The deferral queue lives in memory and is bounded (64 MiB of events): an
  update that does not fit is written to `default` at once, with the same
  warning and metric. Shutdown writes the queue (resolved updates to their
  project, the rest to `default`); after a crash the deferred updates are
  only in the archive, and a replay restores them.
- The project of a run is fixed by its first event (identity,
  [data-model.md section 3](data-model.md#3-identity)).

### 4.8 Distributed tracing headers

`run_trees.py › RunTree.to_headers / from_headers / _Baggage`, JS
`RunTree.toHeaders / fromHeaders`. These are **between the user's services**,
never sent to orrery:

- `langsmith-trace: <dotted_order of the parent run>`. The receiving process
  derives `trace_id` (first segment), the parent id (last segment) and builds
  children under that `dotted_order`. The parent is only a placeholder there;
  the originating process posts it.
- `baggage`: comma-separated `key=value` pairs, values URL-encoded:
  `langsmith-metadata` (JSON), `langsmith-tags` (comma list),
  `langsmith-project`, `langsmith-address`, `langsmith-replicas` (JSON).

Server consequence: runs of one trace arrive from several processes, children
can arrive long before their parent, and a parent may never arrive (its
process crashed). orrery shows such children under a placeholder parent and
never rejects a run because its parent is unknown.

### 4.9 OTel mode

`LANGSMITH_TRACING_MODE=otel|hybrid` (or legacy `LANGSMITH_OTEL_ENABLED`)
exports spans with the OTLP/HTTP protobuf exporter to
`{LANGSMITH_ENDPOINT}/otel/v1/traces` with headers `x-api-key` (empty when
no key is configured, which local mode reads as no key) and
`Langsmith-Project` (`_internal/otel/_otel_client.py`), unless a tracer
provider is already set or `OTEL_EXPORTER_OTLP_*` say otherwise. That
endpoint is orrery's OTLP ingest ([architecture section 11.3](../architecture.md#113-otlp)),
P0; it takes `x-api-key` or `Authorization: Bearer` and the `X-Tenant-Id`
header like the other `/langsmith` routes, and answers in OTLP's shapes
(partial success, `google.rpc.Status`), not `{"detail": ...}`.

What the exporter sends (`_internal/otel/_otel_exporter.py`, observed):
`langsmith.span.kind`, `langsmith.trace.name`,
`langsmith.trace.session_name` (and `session_id` when known),
`langsmith.metadata.<key>` (dicts and lists as JSON text),
`langsmith.span.tags` (comma-separated, `"a, b"`), `gen_ai.prompt` and
`gen_ai.completion` (the run's inputs and outputs as JSON text),
`gen_ai.operation.name`, `gen_ai.system` (`"langchain"` unless the model
names a provider), `gen_ai.request.model`, `gen_ai.response.model`,
`gen_ai.usage.*_tokens`, and an `exception` event with status `ERROR` for
an error. [data-model.md section 4.1](data-model.md#41-fields) maps them.

Ids: the exporter derives `trace_id` from the run's trace UUID and
`span_id` from the first 8 bytes of the run UUID
(`_internal/_otel_utils.py`) only for the deterministic context it builds;
0.14.13 starts every root span in the current OTel context instead (an
empty one when nothing is active), so in OTel mode spans carry fresh OTel
ids and orrery's run ids follow from them
([data-model.md section 3.3](data-model.md#33-otel-ids-and-langsmith-ids)),
not from the SDK's run UUIDs. Reading a run back therefore needs its OTel
ids (or, once served, a `/runs/query` over its project). Hybrid mode
pointed entirely at orrery stores every run twice (once per protocol, with
different ids); this is documented as unsupported.

## 5. Projects (sessions) (P1)

`client.py › create_project, read_project, update_project, has_project,
list_projects, delete_project, _get_optional_tenant_id`; JS `createProject`,
`readProject`, `updateProject`, `hasProject`, `listProjects`,
`deleteProject`.

| Endpoint | Request | Response |
| --- | --- | --- |
| `POST /sessions[?upsert=true]` | `{name, description, extra: {metadata?, …}, id?, reference_dataset_id?, num_examples?, num_repetitions?, evaluator_keys?, tag_value_ids?}`. Python sends a client `id`; JS does not. | **200** `TracerSession`. Name taken: **409** unless `upsert=true`, which updates and returns the existing project. `num_examples`, `num_repetitions`, `evaluator_keys` are transport-only progress hints (stored in `extra.__progress`); `tag_value_ids` is P2 and ignored. |
| `GET /sessions/{id}?include_stats=…` | Python also sends `limit=1` | **200** `TracerSessionResult`; **404** unknown. |
| `GET /sessions?name=&limit=1&include_stats=` | read by name, `has_project` | **200** JSON array (empty array, not 404, when no match: the SDK raises its own not-found). |
| `GET /sessions?…` | `id` (repeated), `name`, `name_contains`, `reference_dataset`, `reference_free`, `dataset_version`, `metadata` (JSON object string, all keys must match), `include_stats`, `limit` (≤ 100), `offset` (at most 1,000,000, else **422**) | **200** JSON array; offset pagination ends when fewer than `limit` items return (`_get_paginated_list`). `GET /sessions?limit=1` is also how the SDK learns `tenant_id` (`_get_optional_tenant_id`). |
| `PATCH /sessions/{id}` | `{name, description, extra, end_time}`; every key present, unset ones `null` | **200** `TracerSession`. **Null fields are ignored.** `extra` replaces the stored extra (the SDK merges metadata client side), **except the reserved key `__progress`**, which orrery owns and keeps: `evaluate()`'s final PATCH sends `extra: {"metadata": …}` only (`_ExperimentManager._end` → `update_project(metadata=…)`), which would otherwise erase the progress hints and evaluator keys just when the comparison view needs them. A client value for `__progress` is ignored. |
| `DELETE /sessions/{id}` | | **204**; the project disappears at once (its name is free again). Its runs are not deleted yet: they stay readable by run and trace id, outside every project query, until the trace store erases them or a replay omits them. |

`TracerSession` (`schemas.py › TracerSession`, pydantic): `id`, `name`,
`description`, `start_time`, `end_time`, `extra`, **`tenant_id` (required; the
workspace id)**, **`reference_dataset_id` (required key, may be `null`)**.
`TracerSessionResult` adds, when `include_stats=true`: `run_count`,
`latency_p50`, `latency_p99` (seconds as numbers or ISO 8601 durations),
`total_tokens`, `prompt_tokens`, `completion_tokens`, `total_cost`,
`prompt_cost`, `completion_cost`, `last_run_start_time`, `feedback_stats`,
`error_rate`, `first_token_p50`, `first_token_p99`, `session_feedback_stats`.

As implemented (served by the processes that serve the API, `all` and
`api`):

- `include_stats` counts the project's **root runs** (traces) for
  `run_count`, `error_rate` and the latency and first-token percentiles
  (seconds as numbers), and its model runs (`llm`, `embedding`) for tokens
  and costs, over every start time a run of the project can have
  (from its creation minus `ORRERY_INGEST_MAX_START_AGE_DAYS` to now plus
  `ORRERY_INGEST_MAX_START_AHEAD_HOURS`). `prompt_cost`,
  `completion_cost` and `total_cost` are each the sum of the known costs
  of those model runs (`null` when none of them has one).
  `last_run_start_time` is the latest run start. `feedback_stats`
  aggregates the feedback on the project's runs (root or not) and
  `session_feedback_stats` the feedback on the project itself (summary
  evaluators' scores), per key as in
  [data-model.md 10](data-model.md#10-feedback) (`{}` without any).
  `first_token_p99` is `null` for now.
- List filters: `id` (repeated), `name` (exact), `name_contains` (case
  insensitive), `reference_dataset`, `reference_free` (`true`: no dataset,
  `false`: experiments only), `metadata` (a JSON object every key of which
  must equal the project's `extra.metadata`), `dataset_version` (the same
  containment on `extra.metadata.dataset_version`, which `evaluate()`'s
  final PATCH writes). Pages are newest first; `limit` above 100 is 422.
- A malformed session id or query value is 422, an unknown id 404 with a
  `detail`. Creating with `reference_dataset_id` needs a live dataset of
  the workspace (404 otherwise, also for a deleted one) and makes the
  project an experiment that records the dataset's latest version as its
  `reference_dataset_version` (none while the dataset has no version).
  `extra.__progress` from a client is ignored on create and on PATCH.
- A PATCH whose `extra.metadata.dataset_version` is a time
  (`evaluate()`'s final PATCH: the newest `modified_at` of the examples it
  ran on, ISO 8601 or Python's `str(datetime)`) re-resolves an
  experiment's `reference_dataset_version` to the newest version of its
  dataset created at or before that time (unchanged when there is none,
  or when the value is no time), and records the PATCH's time as
  `extra.__progress.ended_at`: the SDK has ended the experiment, which
  the derived experiment status uses
  ([data-model.md 11](data-model.md#11-datasets-examples-and-experiments)).
  An orrery API update of the metadata re-resolves the version too, but
  marks no end.

## 6. Feedback (P1)

`client.py › create_feedback, update_feedback, read_feedback, list_feedback,
delete_feedback, _log_evaluation_feedback`; JS `createFeedback`,
`_canBatchFeedback`, `_postFeedback`, `logEvaluationFeedback`.

**Create** goes one of two ways:

- **Batched** as a `feedback.{id}` multipart part when auto-batching is on,
  multipart is enabled, `/info` `version` ≥ 0.8.10 (Python), `trace_id` is set
  and `extend_trace_retention` is true (and, in JS, `run_id` is set).
- Otherwise **`POST /feedback`** (JSON, `exclude_none`). Python retries 404
  up to `stop_after_attempt` times (`retry_on=(LangSmithNotFoundError,)`)
  because LangSmith returns 404 while the run is not yet visible. orrery
  accepts feedback for runs it has not seen yet ([data-model.md section 10](data-model.md#10-feedback))
  and does not return 404 for that.

Feedback object (`schemas.py › FeedbackCreate`, observed):

| Field | Notes |
| --- | --- |
| `id` | Client UUID (v7 from Python 0.14, v4 elsewhere). Re-sending the same id is idempotent. Optional on `POST /feedback`, as in LangSmith's API (both SDKs always send one): without it orrery assigns the id of the request, a UUIDv7 the archive records, so a replay assigns the same. |
| `run_id`, `trace_id` | Target run and its trace; `run_id` defaults to `trace_id`. Both `null` for project-level feedback. |
| `session_id` | The target run's project (or the project itself for project-level feedback). Python warns when run feedback has no `session_id`. |
| `start_time` | The target run's start time (lets LangSmith locate the run). |
| `key` | Metric name. |
| `score` | `bool`, `int`, `float` or `null` (Python rounds floats to 4 decimals). |
| `value` | Any JSON value (string, number, bool, object) or `null`. |
| `comment`, `correction` | String; JSON object or string. |
| `feedback_source` | `{type: "api" \| "model" \| "app", metadata, user_id, user_name}`. **The evaluator run that produced the score is `feedback_source.metadata.__run.run_id`** (not a top-level field). |
| `feedback_config` | `{type: continuous \| categorical \| freeform, min, max, categories}`. |
| `comparative_experiment_id`, `feedback_group_id` | Pairwise experiments (P2 semantics, stored now). |
| `extra` | Free JSON; evaluator errors set `extra.error = true`. |
| `error` | Bool flag. |
| `created_at`, `modified_at` | Client timestamps; orrery keeps its own. |
| `extend_trace_retention`, `_skip_trace_upgrade` | Retention hints; ignored. |
| `address` | Agent addressing; P2. |

Other endpoints:

| Endpoint | Request | Response |
| --- | --- | --- |
| `GET /feedback/{id}` | | **200** `Feedback` (`run_id`, `trace_id` keys required, may be `null`; `created_at`, `modified_at` required). |
| `GET /feedback?run=&key=&source=&limit=&offset=` | `run`, `key`, `source` repeated; extra filters passed through `**kwargs` (`session`, `has_comment`, `has_score`, `level`, …) are P2 | **200** JSON array. |
| `PATCH /feedback/{id}` | subset of `{score, value, correction, comment}` | **200**; omitted keys unchanged. |
| `DELETE /feedback/{id}` | | **200** `{}`. |

P2: `POST /feedback/tokens`, `GET /feedback/tokens`,
`POST|GET /feedback/tokens/{token}` (presigned feedback).

**As implemented** (the `/feedback` routes are served by the processes
that serve the API, `all` and `api`; batched `feedback.{id}` parts by the
ones that run ingest):

- `POST /feedback` answers **200** with the stored `Feedback`; re-sending
  an id rewrites the entry (same target, filing and `created_at`). It is
  accepted for runs not stored yet: the entry is filed under the
  `session_id` and `start_time` it names, or left unfiled and found
  through its run once the run arrives
  ([data-model.md 10](data-model.md#10-feedback)). A `session_id` that
  names no project of the workspace is dropped for run feedback and
  answered **422** for project-level feedback (`run_id` null, as summary
  evaluators send it). The body must be identity-encoded JSON of at most
  1 MiB (422 for another `Content-Encoding`, 413 beyond).
- **Feedback configs.** A key's config is set through orrery's API
  (`/api/v1/feedback-configs`) or by the first feedback of the key that
  carries a `feedback_config`, which is stored as the key's (LangSmith's
  rule). Feedback on a key with a config must carry exactly that config
  if it carries one, and fit it: a continuous score within `min` and
  `max`, a categorical score equal to a category's value and a value
  equal to a category's label or value; freeform accepts anything.
  `POST /feedback` and `PATCH` answer **422** naming the field
  otherwise; a batched part that does not fit is dropped and counted
  (`invalid_feedback`), the rest of its request stored. Invalid feedback
  is never stored with a flag. JS 0.11.2 sends the config as
  `feedbackConfig`; both spellings are accepted as described below.
- `GET /feedback/{id}`: **200** `Feedback` with `run_id` and `trace_id`
  always present (`null` for project-level feedback), `session_id` (the
  project, also resolved through the run for unfiled entries),
  `start_time`, `feedback_source` (`type`, `metadata` with `__run`,
  `user_id`, `user_name`), `extra`; **404** for an unknown or deleted id
  (and an id of another workspace), **422** for an id that is not a UUID.
- `GET /feedback`: `run` (repeated; empty values, which Python sends when
  it names no runs, are ignored), `key` (repeated), `source` (repeated:
  `api`, `model`, `app`), `session` (one project: its runs' feedback,
  filed or resolved, and its project-level feedback), `limit` (at most
  100; larger values give pages of 100), `offset` (at most 1,000,000).
  Without filters it lists the workspace's feedback. Newest first.
- `PATCH /feedback/{id}`: a merge patch of `score`, `value`, `comment`,
  `correction` (omitted keys unchanged, an explicit `null` clears);
  **200** with the entry, **404** unknown, **422** when it changes the
  score or value so that the entry does not fit the key's config (a
  change of the comment or correction alone is not checked).
- `DELETE /feedback/{id}`: **200** `{}`, **404** unknown.
- Every accepted change is archived before it is answered
  (`langsmith-feedback`, `langsmith-feedback-update`,
  `langsmith-feedback-delete`, [data-model.md 8.4](data-model.md#84-raw-event-archive))
  and replays to the same row.

### 6.1 Feedback config management (P1)

**Served in milestone 2b; exercised through both pinned SDKs.**

Sources: Python `client.py › create_feedback_config, list_feedback_configs,
update_feedback_config, delete_feedback_config`; JS `client.js ›
createFeedbackConfig, listFeedbackConfigs, updateFeedbackConfig,
deleteFeedbackConfig` (the installed versions in section 0).

| Method and path | Request | Response |
| --- | --- | --- |
| `POST /feedback-configs` | `{feedback_key, feedback_config, is_lower_score_better?, is_enforced?}` | **200** config; identical creates return the existing config, a different config on the same key is **400**. |
| `GET /feedback-configs` | Repeated `key`, `name_contains`, `limit` (1–100), `offset` | **200** array, ordered by key. |
| `PATCH /feedback-configs` | `{feedback_key, feedback_config?, is_lower_score_better?}` | **200** config; omitted properties unchanged; **404** unknown key. |
| `DELETE /feedback-configs` | Query `feedback_key` | **204**; **404** unknown; **409** while an annotation rubric uses it. |

The config response has `feedback_key`, `feedback_config`, `tenant_id`
(the workspace), `modified_at`, `is_lower_score_better` and `is_enforced`.
orrery always enforces its one config per workspace/key, so `is_enforced`
is always true; the SDK create hint does not weaken validation. Creation
and partial updates are atomic. Omitting the direction preserves an
existing key's direction and defaults a new key to false.

Feedback creates accept both `feedback_config` and the JS SDK's
`feedbackConfig`. If both are supplied, their parsed configs must agree;
a mismatch is **422** (or a rejected part in a multipart batch). Config
validation otherwise follows section 6. Neither spelling bypasses it.

## 7. Datasets and examples (P1)

`client.py › create_dataset, read_dataset, has_dataset, list_datasets,
delete_dataset, update_dataset_tag, list_dataset_versions,
read_dataset_version, create_examples, create_example,
_upload_examples_multipart, _update_examples_multipart,
_prepare_multipart_data, read_example, list_examples, update_example(s),
delete_example(s), create_example_from_run`; JS the corresponding camelCase
methods and `_uploadExamplesMultipart`.

### 7.1 Datasets

| Endpoint | Request | Response |
| --- | --- | --- |
| `POST /datasets` | `{name, description?, data_type: kv \| llm \| chat, inputs_schema_definition?, outputs_schema_definition?, transformations?, extra: {metadata, source}, tag_value_ids?}` | **200** `Dataset`; **409** when the name is taken. |
| `GET /datasets/{id}` | Python adds `limit=1` | **200** `Dataset`; **404**. |
| `GET /datasets?name=&limit=1` | read by name, `has_dataset` | **200** array (empty when absent). |
| `GET /datasets?…` | `id` (repeated), `data_type`, `name`, `name_contains`, `metadata` (JSON string), `limit`, `offset` | **200** array. |
| `DELETE /datasets/{id}` | | **204**, empty body (soft delete; experiments keep their link). |
| `PUT /datasets/{id}/tags` | `{as_of, tag}` | **200**; `as_of` resolves like a read: the tag points at the newest version created at or before `as_of` (**400** if there is none). The pytest plugin tags `dataset.modified_at` or an example's `modified_at`, which need not equal a version timestamp. |
| `GET /datasets/{id}/versions?search=&limit=&offset=` | | **200** `[{tags, as_of}]`, newest first. |
| `GET /datasets/{id}/version?as_of=` or `?tag=` | exactly one | **200** `{tags, as_of}`: the newest version at or before `as_of`, or the tagged one. |

`Dataset` (`schemas.py › Dataset`): `id`, `name`, `created_at` required;
`description`, `data_type`, `modified_at` (the later of the dataset row's
last update and its latest version's `created_at`), `example_count`, `session_count`,
`last_session_start_time`, `inputs_schema_definition`,
`outputs_schema_definition`, `transformations`, `metadata`. `tenant_id` comes
from `GET /sessions?limit=1` (5).

Rules (the processes that serve the API serve these routes, `all` and
`api`):

- A `Dataset` carries the fields above and `tenant_id` (the workspace).
  `metadata` is the create's `extra.metadata` (a JSON object; NUL
  characters become U+FFFD, [2.5](#25-validation-and-json-decoding));
  `extra.source` and `tag_value_ids` (P2) are not kept. `example_count`
  counts the examples at the latest version, `session_count` the live
  experiments on the dataset and `last_session_start_time` is the newest
  of their start times.
- **Schemas and transformations are stored, not enforced** (a divergence
  from LangSmith, [ADR 0012](../adr/0012-dataset-schemas-are-stored-not-enforced-yet.md)):
  examples are not checked against `inputs_schema_definition` and
  `outputs_schema_definition`, a schema change does not check the
  existing examples (LangSmith answers 400 naming those that do not
  match), schemas are accepted on every `data_type`, and
  `transformations` are never applied.
- A name is 1 to 1,024 bytes without NUL. A body or query value that does
  not parse, an unknown `data_type`, or schemas that are not JSON objects
  are **422**; an unknown dataset id is **404**, a malformed one **422**
  (as for sessions).
- `GET /datasets`: `id` (repeated), `data_type`, `name` (exact),
  `name_contains` (case insensitive), `metadata` (a JSON object every key
  of which must equal the dataset's), `limit` (1 to 100, else 422),
  `offset` (at most 1,000,000). Newest first.
- `PATCH /datasets/{id}` (JS `updateDataset`): `name`, `description`,
  `inputs_schema_definition`, `outputs_schema_definition`, `metadata`;
  `null` fields are ignored. **409** for a taken name.
- `DELETE /datasets/{id}`: **204**.
- `PUT /datasets/{id}/tags`: **200** `{tags, as_of}` of the version the
  tag now points at; **422** for a tag that is empty, longer than 256
  bytes, holds control characters or is `latest`.
- `GET /datasets/{id}/versions`: `search` keeps the versions with a tag
  containing it (case insensitive); `limit` 1 to 100, `offset`.
- `GET /datasets/{id}/version`: **404** when nothing resolves (an unknown
  tag, a time before the first version); both or neither of `as_of` and
  `tag` is **422**. `as_of` is accepted as RFC 3339 and as Python's
  `str(datetime)` (`2026-10-28 12:34:56.123456+00:00`), which
  `read_dataset_version` sends.

### 7.2 Examples

With `dataset_examples_multipart_enabled` (3), creates and updates use the
platform endpoints:

- `POST /v1/platform/datasets/{dataset_id}/examples` (create) and
  `PATCH /v1/platform/datasets/{dataset_id}/examples` (update), multipart:

  | Part name | Content |
  | --- | --- |
  | `{example_id}` | JSON `{created_at?, metadata?, split?, source_run_id?, use_source_run_io?, use_source_run_attachments?}` |
  | `{example_id}.inputs` | JSON object |
  | `{example_id}.outputs` | JSON object (reference outputs) |
  | `{example_id}.attachment.{name}` | bytes, `Content-Type: <mime>; length=<n>` |
  | `{example_id}.attachments_operations` | update only: `{rename: {old: new}, retain: [names]}` |

  JS uses `FormData`, so parts carry `filename="blob"`. Python generates ids
  client side; JS generates them when missing. Response **200**
  `{"example_ids": [...], "count": n, "as_of": "<version timestamp>"}`
  (`schemas.py › UpsertExamplesResponse`). One request is one new dataset
  version. `use_source_run_io: true` copies the source run's inputs and
  outputs server side; `split` is a string or a list, stored as the example's
  splits and returned in `metadata.dataset_split`. A create that names none is
  in the default split `base`, which is also a valid name, and an update that
  names none keeps the example's splits
  ([data-model.md 11](data-model.md#11-datasets-examples-and-experiments)).

  **Creating an example whose id exists.** Example ids are unique per
  workspace ([data-model.md 2](data-model.md#2-tenancy-keys)). The request is
  one dataset version and is applied all or nothing:

  | The id is … | Result |
  | --- | --- |
  | unknown in the workspace | created |
  | a live example of this dataset | **409** for the request, nothing written (the pytest plugin's `sync_example` uses deterministic uuid5 ids and relies on this 409 when pytest-xdist workers race) |
  | a deleted example of this dataset | reopened: a new revision at the new version, same `examples` row |
  | an example (live or deleted) of another dataset of the workspace, a deleted dataset included | **409** (moving an example between datasets is not supported in v1; the ids of a deleted dataset's examples stay taken) |
  | used in another workspace | irrelevant: created, and nothing about the other workspace is revealed |

- `GET /examples/{id}?as_of=` → **200** `Example` (`id`, `dataset_id`,
  `inputs`, `outputs`, `metadata`, `created_at`, `modified_at`,
  `source_run_id`, `attachment_urls?`).
- `GET /examples?dataset=&id=&as_of=&splits=&inline_s3_urls=&filter=&metadata=&select=&exclude_default_fields=&limit=&offset=`
  → **200** array. `as_of` is a timestamp or a tag; `filter` (the LangSmith
  comparator DSL over examples) is P2; `metadata` is a JSON object string
  (all keys must match).
- `DELETE /examples/{id}`, `DELETE /examples?example_ids=…` → **200**/**204**
  (closes the example's revision; earlier versions still contain it).
- `attachment_urls` entries are `{"attachment.<name>": {presigned_url,
  mime_type}}`; see [7.3](#73-attachment-urls) for `presigned_url`.

- **P1 legacy JSON endpoints**, used by Python's `create_example`,
  `create_examples`, `update_example` and `update_examples` when `/info` has
  no `dataset_examples_multipart_enabled` flag, which is the case for the
  rest of a client's life after one failed `/info` (section 3):
  `POST /examples` (one example, JSON), `POST /examples/bulk` (a JSON array),
  `PATCH /examples/{id}` and `PATCH /examples/bulk`. They are thin adapters
  onto the multipart write path: same validation, one dataset version per
  request, the same id rules (above), and the same responses (`Example`, or
  the list of created examples).

Rules of the example endpoints (served by the processes that serve the
API):

- **Multipart writes.** The body may be `gzip` or `zstd` encoded (neither
  SDK compresses it today) and is read as a stream: attachments go
  straight to the blob store, JSON parts are held within the API's read
  memory budget (**429** with `Retry-After` when there is no room), at
  most 256 MiB decoded (**413**), at most 20,000 examples (**413**
  beyond); a preamble, boundary or part headers over 64 KiB make the
  body unreadable (**422**), as for `/runs/multipart` (4.4); an
  attachment's content type over 255 bytes, or more than 100 attachments
  for one example, is **422**, more than 1,000 attachments in one request
  **413**. The body must be read and its attachments stored within 300
  seconds (**400** otherwise). Part names are
  exactly the forms above (the attachment name runs to the end of the
  part name, so it may hold periods); any other part, a field or
  attachment part before its example's main part, a JSON part that is not
  an object (`null` outputs mean none), a part or main part that comes
  twice, or `attachments_operations` on a create is **422** for the
  request. Main-part fields other than those
  above are ignored, and an update reads only `metadata` and `split`.
  JSON is decoded leniently ([2.5](#25-validation-and-json-decoding)):
  lone surrogates become U+FFFD; NUL is kept in inputs and outputs and
  replaced in metadata. Inputs and outputs over 64 KiB are offloaded to
  the blob store like run payloads.
- A create needs `{id}.inputs` unless it sets `use_source_run_io` (**422**).
  `use_source_run_io` reads the source run (**404** when it is not
  stored) and copies its merged inputs and outputs (each only when the
  create sends none) and its attachments, inside the blob store (an
  uploaded attachment wins a name clash); `use_source_run_attachments`
  copies the named attachments (**422** for a name the run lacks). An
  update or a delete of an example that is not a live example of the
  dataset is **404**, of an example of another dataset **409** (examples
  do not move); an unknown dataset is **404**; the id rules above give
  **409**. Errors name the example id, never a value.
- **Reads.** `GET /examples` needs `dataset` or `id` (**422** otherwise).
  With `dataset` (**404** when it does not exist), `as_of` is a time or a
  tag of it (**404** for an unknown tag; a time before the first version
  reads nothing). With `id` alone (repeated, at most 1,000), each example
  is read at its own dataset's newest version created at or before
  `as_of`, which must then be a time. `splits` (repeated) keeps examples
  in any of them (`base` selects the default split, whether given or
  defaulted), `metadata` (a JSON object) those whose metadata as read,
  `dataset_split` included, holds every key with an equal value (a list
  matches when it holds the listed items); `limit` 1 to 100 (else 422),
  `offset` at most 1,000,000. Newest first by the example's (`created_at`, `id`);
  `order` is ignored. `filter` (P2) is **422**. `inline_s3_urls` is
  ignored: attachment URLs are always the absolute signed URLs of 7.3.
- `select` names the fields returned besides `id`; without it the
  defaults are `created_at`, `modified_at`, `dataset_id`,
  `source_run_id`, `metadata`, `inputs` and `outputs`, as LangSmith's;
  `attachment_urls` comes only when selected (which `include_attachments`
  does). `exclude_default_fields=true` returns `id` and the selected
  fields only. A field LangSmith does not have is **422**; `name` is
  accepted and never returned (orrery's examples have no names). `GET /examples/{id}` returns every field, `attachment_urls`
  included (**404** when the example does not exist at the version read).
- An `Example` carries `id`, `dataset_id`, `inputs`, `outputs` (`null`
  when it has none), `metadata` (always with `dataset_split`, a list:
  the pytest plugin pops it without a default), `created_at`,
  `modified_at`, `source_run_id`, and `attachment_urls` (`{}` without
  attachments).
- **Deletes** answer **200** `{}`. `DELETE /examples?example_ids=…` (1 to
  1,000, else **422**) is all or nothing: **404** when an id is not a live example;
  the examples of several datasets get one version per dataset.
- **Legacy JSON** (bodies of at most 64 MiB, held within the read budget):
  `POST /examples` takes `{dataset_id, id?, created_at?, inputs, outputs?,
  metadata?, split?, source_run_id?, use_source_run_io?}` and answers the
  `Example`; `POST /examples/bulk` takes an array of at most 20,000 of
  those (**413** beyond), all of one dataset (**422** otherwise), and
  answers the array of created
  `Example`s; `PATCH /examples/{id}` takes `{inputs?, outputs?, metadata?,
  split?, dataset_id?, attachments_operations?}` (`null` fields are
  ignored; a `dataset_id` other than the example's is **409**, examples
  do not move) and answers the `Example`; `PATCH /examples/bulk` takes an
  array of those with `id`, all of one dataset, and answers
  `{example_ids, count, as_of, message}`.

P2: `POST /v1/platform/examples/multipart` (upsert),
`POST /v1/platform/datasets/examples/delete` (hard delete),
`GET /datasets/{id}/versions/diff`, `GET|PUT /datasets/{id}/splits`,
`POST /datasets/upload` (CSV), dataset sharing and `/public/...` endpoints,
`GET /datasets/{id}/openai_ft`.

`PUT /datasets/{id}/splits`, when built: adding an example whose only split is
`base` replaces `base`, as `split` on an update does; adding any other example
appends the split, and adding to `base` appends `base`. Removing an example's
last split leaves it in `base`, so removing `base` from an example only in
`base` changes nothing and succeeds. The handler writes `base` itself, because
the column refuses an empty list. Since a given and a defaulted `base` are one
state, an example that named only `base` also leaves it when added elsewhere;
adding it to `base` afterwards keeps both.

`create_example_from_run` reads the run (`GET /runs/{id}`) and creates the
example client side, so it needs no endpoint of its own.

### 7.3 Attachment URLs

`attachment_urls` (examples) and `s3_urls` (runs, [section 9](#9-reading-runs-p1))
map `attachment.<name>` to `{presigned_url, mime_type}`. Both SDKs download
every listed attachment eagerly: on `read_example`, `list_examples` (which
`evaluate()` calls with `inline_s3_urls=true`), `read_run` and `list_runs`,
whose default `select` includes `s3_urls` in Python (JS `listRuns` returns
them when `select` names `s3_urls`; JS refuses attachment names with
periods).

What the SDKs do with `presigned_url` rules out relative paths and API-key
authentication:

- Python (`client.py › _convert_stored_attachments_to_attachments_dict`)
  joins a relative value onto the endpoint path with `_construct_url`
  (`attachments/abc` → `…/langsmith/attachments/abc`, but
  `/langsmith/attachments/abc` → `…/langsmith/langsmith/attachments/abc`) and
  downloads it with a bare `requests.get`: **no `x-api-key`**, no session
  headers. A failure only logs a warning and yields a reader that raises
  later.
- JS (`client.js` `readExample`, `listExamples`) resolves it with
  `new URL(value, apiUrl)`, standard URL resolution, which disagrees with
  Python on both forms above.
- Both use an absolute `http(s)://…` value unchanged.

So orrery always returns an **absolute, self-authorizing URL**:

```
{base}/langsmith/attachments/{token}
token = base64url(payload) "." base64url(HMAC-SHA256(key, payload))
payload = {"w": <workspace_id>, "k": <blob key>, "t": <content type>, "e": <expiry, Unix seconds>, "i": {"s": <original size>, "h": <BLAKE3>}}
```

- In local mode the request authority must pass admission even when a public
  URL is configured; forwarded headers never supply a trusted URL base.
- `{base}` is `ORRERY_PUBLIC_URL` when set. Otherwise, in local mode, it is the
  scheme and host of the request that listed the attachment (the SDK just
  reached orrery there, so it can reach the download too, and admission checked
  that authority). In API-key mode the request never supplies it: `{base}` is the
  HTTP listener's own origin, on loopback when it listens on every address, so
  a deployment reached through another name sets `ORRERY_PUBLIC_URL`
  ([ADR 0029](../adr/0029-attachment-url-origin-outside-local-mode.md)).
- The HMAC key is `ORRERY_URL_SIGNING_KEY` (shared by every process of a
  deployment; local mode generates one at startup). The token binds the
  workspace and the blob key, expires after 1 hour, and is the only
  authorization: `GET /langsmith/attachments/{token}` needs no `x-api-key`,
  verifies the signature (in constant time, before parsing the payload),
  the expiry and that the key is an attachment of the token's workspace
  (**403** `{"detail": "invalid or expired attachment URL"}` otherwise;
  **404** when the blob is gone), and streams the blob with its content
  type (`application/octet-stream` if it is not a valid header value),
  `Content-Length` and `Cache-Control: private, max-age=<remaining>`.
- Because the content type is the uploader's, the response is always a
  download: `Content-Disposition: attachment`,
  `X-Content-Type-Options: nosniff` and
  `Content-Security-Policy: sandbox; default-src 'none'`, so an uploaded
  HTML file cannot run as a page of orrery's origin. Only processes that
  hold `ORRERY_URL_SIGNING_KEY` serve the route.
- The token is not logged (request logs show the route, not the path).
- The signature binds the original size and hash. Downloads apply the
  same integrity checks as authenticated attachment reads (data model
  8.2): a size mismatch answers **502**; a hash mismatch terminates the
  stream before its last chunk. Older readers ignore the additive `i`
  claim. Older tokens without it remain readable using trusted metadata
  for that exact blob in retained run uploads or example revisions;
  **404** when that metadata is no longer available. Original integrity
  metadata is never reconstructed from the bytes being checked.
- orrery's own API serves attachments with normal authentication
  (`GET /api/v1/runs/{run_id}/attachments/{name}`).

## 8. `evaluate()` and `aevaluate()`

**P1.** `evaluation/_runner.py › evaluate, _ExperimentManager,
_ExperimentManagerMixin._create_experiment, _forward, _run_evaluators,
_apply_summary_evaluators, _end, _load_traces_for_experiment,
_load_examples_map`; `evaluation/_arunner.py` (same endpoints);
`client.py › _log_evaluation_feedback`; JS `evaluation/_runner.js ›
_ExperimentManager`. Observed sequence (Python; JS is the same except where
noted):

1. `GET /info`.
2. Resolve the data: `GET /datasets?name=<name>&limit=1` (or by id), then
   `GET /examples?dataset=<id>&offset=0&limit=100&inline_s3_urls=true`
   (paged; `as_of` and `splits` when the caller passes a version or splits).
3. `GET /sessions?limit=1` (tenant id for URLs).
4. **Create the experiment**: `POST /sessions` with
   `{name: "<prefix>-<8 hex>", id, description, reference_dataset_id,
   extra: {metadata: {revision_id, __ls_runner: "py_sdk_evaluate", git: {…},
   …user metadata}}, num_repetitions, evaluator_keys}`. On **409** the SDK
   retries with a 6-hex suffix up to 10 times.
5. **Target runs** (per example, per repetition): normal tracing into the
   experiment project (`session_name` = experiment name). The root run's post
   and patch carry `reference_example_id` = example id;
   `extra.metadata` carries `example_version` (the example's `modified_at`),
   `num_repetitions`, the experiment metadata, `ls_method: "traceable"`. With
   `error_handling="ignore"`, `reference_example_id` is set only on success.
6. **Evaluators**: each evaluator call is traced as its own trace in the
   project **`evaluators`** (Python: run id is a UUIDv4;
   `extra.metadata` has `experiment`, `reference_example_id`,
   `reference_run_id`, `target_run_id`; JS also sets
   `reference_example_id` on the evaluator root run). Its result becomes
   feedback on the target root run: `{run_id, trace_id, session_id:
   <experiment id>, start_time: <target run start>, key, score, value,
   comment, correction, feedback_source: {type: "model", metadata: {__run:
   {run_id: <evaluator run id>}}}, feedback_config, extra}`, sent as a
   `feedback.{id}` multipart part in the same batches as the runs. Evaluator
   exceptions produce feedback with `extra.error: true` and the exception in
   `comment`.
7. **Summary evaluators** (`_apply_summary_evaluators`): project-level feedback
   with `run_id: null`, `session_id: <experiment id>`, sent with
   `POST /feedback` (no `trace_id`, so never batched).
8. **End**: `PATCH /sessions/{experiment id}` with `{name: null, description:
   null, end_time: null, extra: {metadata: {…previous…, dataset_version:
   <max example modified_at>, dataset_splits: ["base", …]}}}`. The SDKs do
   **not** set `end_time`; orrery derives "finished" from run activity and
   this PATCH ([data-model.md 11](data-model.md#11-datasets-examples-and-experiments)).
   `extra.__progress` survives this PATCH (section 5), which re-resolves
   the experiment's dataset version and records `__progress.ended_at`.
   The PATCH can arrive before the last batches of runs (the SDKs send runs from a
   background queue), so the status rule does not trust it while a root
   run is open.
9. Results stay client side (`ExperimentResults`); `client.flush()` /
   `awaitPendingTraceBatches()` drains the queue.

Reading experiments back (also P1):

- `evaluate(target=<existing experiment>, …)` loads runs with
  **`POST /runs/query`** `{session: [<id>], is_root: true}`
  (cursor-paginated) and examples with
  `GET /examples?dataset=<reference_dataset_id>&as_of=<metadata.dataset_version>`;
  `GET /sessions/{id}` or `?name=` resolves the experiment. Its evaluator
  feedback goes to the existing root runs, and it ends with the same final
  PATCH.
- `get_test_results` (Python, needs pandas) loads the root runs with
  `POST /runs/query` `{session, is_root: true, select: [id,
  reference_example_id, inputs, outputs, error, feedback_stats,
  start_time, end_time]}` and their examples with
  `GET /examples?id=…&id=…` (50 at a time).
- `list_projects(reference_dataset_id=…)` is `GET /sessions?reference_dataset=<id>`.
- The UI's comparison view uses orrery's API (`/api/v1/experiments`,
  `POST /api/v1/experiments/compare`), not these endpoints.

P2: `evaluate_comparative` (`POST /datasets/comparative` returning a
`ComparativeExperiment`; feedback with `comparative_experiment_id` /
`feedback_group_id`), `POST /datasets/{id}/runs` (`get_experiment_results`,
deprecated), `POST /sessions/{id}/insights`.

## 8a. Deleting runs: `POST /runs/delete` (P1)

Body `{"session_id": "<uuid>", "trace_ids": ["<uuid>", ...]}`, both required,
at most 1000 ids; unknown fields are 422. Only an admin principal (an `admin`
key or the local user); others 403. Answers 200 `{}`: the trace is fenced and
a tombstone written before the answer, and its rows go in the background.
Ids with stored runs only in another project are ignored; ids with no stored
run are fenced, so a late span cannot create them
([data-model.md 4.4](data-model.md#44-personal-data)).

## 9. Reading runs (P1)

Every trace-store read has a monotonic deadline (default three seconds,
`ORRERY_TRACE_READ_TIMEOUT_MS`), including time waiting for read capacity.
Aggregates over a range (session statistics) have their own, longer one
(default 36 seconds, `ORRERY_TRACE_HEAVY_READ_TIMEOUT_MS`), since their cost
grows with the range. Expiry returns 503 with `Retry-After: 1`, including when
ClickHouse accepts a connection but stops answering, which fails aggregates
after about 30 seconds by default: the shorter deadline, then 27 seconds of
silence. An answer or a refusal from ClickHouse inside that silence, however
slow, lets the aggregate run on to its own deadline. A server that takes longer
than that over a liveness check can fail an aggregate that needed the last
seconds of its deadline. The same rule applies to native
`/api/v1` trace-store reads. This is a per-storage-operation limit, not a total
HTTP request budget for multiple dependencies. Ingest does not use these
deadlines: looking up a run's identity for a write waits as long as the write.

Missing and foreign project IDs in a run query's `session` list contribute no
runs. Mixed lists return only accessible projects; if none are accessible the
result is empty. Missing and foreign IDs are indistinguishable.

| Endpoint | Source | Contract |
| --- | --- | --- |
| `GET /runs/{run_id}` | `client.py › read_run`; JS `readRun` | **200** `Run`: `id`, `name`, `run_type`, `start_time`, `end_time`, `inputs`, `outputs`, `error`, `extra`, `events`, `tags`, `trace_id`, `dotted_order`, `parent_run_id`, `parent_run_ids`, `session_id`, `reference_example_id`, `status`, `prompt_tokens`, `completion_tokens`, `total_tokens`, `prompt_token_details`, `completion_token_details`, `prompt_cost`, `completion_cost`, `total_cost`, `first_token_time`, `feedback_stats`, `app_path`, `s3_urls` (attachments, [7.3](#73-attachment-urls)). Full payload values (offloaded ones fetched from the blob store). |
| `POST /runs/query` | `client.py › list_runs, _get_cursor_paginated_list`; JS `listRuns` | Body: any of `session` (list), `id`, `trace`, `parent_run`, `run_type`, `reference_example`, `is_root`, `error`, `start_time`, `query`, `filter`, `trace_filter`, `tree_filter`, `select`, `limit`, `cursor`. Response `{"runs": [Run…], "cursors": {"next": <opaque string or null>}}`; the SDK repeats the body with `cursor` until `next` is null or `runs` is empty. `filter` is LangSmith's comparator DSL (`and(eq(run_type, "llm"), gt(latency, 2))`): v1 supports `and`, `or`, `not`, `eq`, `neq`, `gt`, `gte`, `lt`, `lte`, `has` (tags), `search`, `in` on `id`, `name`, `run_type`, `status`, `error`, `start_time`, `end_time`, `latency`, `total_tokens`, `total_cost`, `tags`, `metadata_key`/`metadata_value`, `feedback_key`/`feedback_score`/`feedback_value`, `thread_id`; anything else is **400** naming the unsupported part. `trace_filter`/`tree_filter` are P2 (400). |
| `POST /runs/stats` | `get_run_stats` | P2. |

**Never `null` in a `Run`.** Python validates every row with pydantic
(`schemas.py › RunBase.name: str`, `run_type: str`, `Run.dotted_order: str =
""`), and `list_runs` builds `Run(**row)` per row, so one `null` aborts the
whole iteration (`list_runs` on a project, `evaluate()` on an existing
experiment, `get_test_results`, `read_run`). The merged state can lack these
fields (a run whose end arrived before its start; every OTLP run stores no
`dotted_order`), so the compatibility reads fill them:

| Field | Value when the merged state has none |
| --- | --- |
| `name` | `""` |
| `run_type` | `"chain"` |
| `dotted_order` | OTLP runs: derived from the parent chain within the trace ([data-model.md 6](data-model.md#6-dotted_order)), the same way the trace API derives it; a run whose ancestors are not stored starts the chain at the first stored ancestor; `/runs/query` derives it per page, from the skeletons of the page's traces. `""` only if nothing can be derived. |
| `trace_id`, `id`, `start_time` | always present (run identity) |
| `inputs` | `{}` (pydantic requires an object) |

| `GET|PUT|DELETE /runs/{id}/share`, `/public/{token}/...` | sharing | P2. |
| `POST /runs/group` | JS only | P2. |

**`POST /runs/query` as implemented.**

- **Scope.** `session` (one id or a list, at most 50) selects projects;
  without it, `id`, `trace` or `parent_run` name the runs, and one of the
  four is required (400 otherwise). `id` holds at most 1,000 runs, alone or
  narrowing a `session` (400 otherwise). The trace store needs a
  start-time range: for sessions it runs from the earliest project's
  creation minus `ORRERY_INGEST_MAX_START_AGE_DAYS` (ingest refuses runs
  that started earlier) to now plus `ORRERY_INGEST_MAX_START_AHEAD_HOURS`;
  for runs named by id, trace or parent it spans their stored start times.
  `start_time` raises the lower bound. Unknown sessions, ids or traces give
  an empty page, not an error.
- **Narrowing.** `run_type`, `reference_example` (a list), `is_root`,
  `error` (`true`: failed runs), `parent_run`, `trace`, `id`, `query`
  (full-text search, as `search`), and `filter`. `execution_order: 1` (the
  JS SDK's legacy root filter) means `is_root: true`. Unknown keys are
  ignored; `trace_filter` and `tree_filter` are 400.
- **Filter language.** Besides the fields above, `filter` accepts
  `first_token_time`, `prompt_tokens`, `completion_tokens`, `prompt_cost`,
  `completion_cost`, `trace_id`, `parent_run_id`, `reference_example_id`
  and `is_root`. `latency` is in seconds. `error` compared with `null` or a
  boolean tests whether the run failed, with a string compares the
  message. `eq(metadata_key, "k")` and `eq(feedback_key, "k")` alone test
  that the key exists; within one `and(...)` they pair with
  `eq(metadata_value, "v")` and with comparisons of `feedback_score`
  (booleans as 1 and 0) and `eq` or `neq` of `feedback_value` (a string,
  number or boolean, compared as `FilterFeedback` in `api/openapi.yaml`
  says; LangSmith's documentation lists only `feedback_key` and
  `feedback_score`, its UI also filters on feedback values). Each paired
  comparison is met by some entry of the key. Literal values are never
  repeated in errors.
- **Order and pages.** By start time, newest first (`order: "asc"` for the
  reverse), ties by run id in the same direction
  ([data model 6](data-model.md#6-dotted_order)), `cursors.next` until `null`. `limit` is the page size, at most
  100 (the default): a larger one, or 0, gives pages of 100. Both SDKs send
  the caller's own limit unchanged (`client.py › list_runs` puts
  `limit=500` in the body; JS `listRuns` likewise) and stop iterating at it
  themselves, so it must not be refused.
- **Rows.** `select` picks the `Run` fields; `id`, `name`, `run_type`,
  `start_time`, `trace_id` and `dotted_order` always come, and without
  `select` every field does. Payloads are complete (offloaded ones fetched
  from the blob store); a page stops before the run whose offloaded
  payloads would take it over 64 MiB (at least one run per page), and its
  cursor continues after the last run returned. The payloads a page or a
  `GET /runs/{id}` holds are reserved from a process-wide read budget
  before they are read (`ORRERY_API_READ_BUFFER_BYTES`); a read that finds
  no room within 5 s is answered **429** with `Retry-After` (both SDKs
  retry it). `dotted_order` is derived
  per page from the page's traces, read at once.

`GET /runs/{run_id}` also returns `parent_run_ids` (the ancestors named by
`dotted_order`, root first), token and cost details from the run's
`usage_metadata` (`prompt_token_details` from `input_token_details`,
integers only (a stored count such as `3.0` or `1E+003` reads as the integer
`3` or `1000`); `completion_token_details`, `prompt_cost_details`,
`completion_cost_details` likewise), `app_path: null` (orrery's UI routes
are not LangSmith's), and `s3_urls` only from processes that hold
`ORRERY_URL_SIGNING_KEY` (empty otherwise). The `/langsmith/runs` prefix,
reads included, is served by the processes that run ingest (`all`,
`ingest`); in other processes those routes, like every unimplemented
path under `/langsmith`, answer 501.

`is_root` is the stored fact. A rootless trace is not listed by `is_root:
true` and not counted in session stats; read it by `trace`, or through
orrery's `POST /api/v1/traces/query`. /api/v1 `rootless_*` counts have no
LangSmith field.

### 9.1 Token and cost rollups

**LangSmith's semantics, as established.** The SDK schemas give a run
`prompt_tokens`, `completion_tokens`, `total_tokens`, `prompt_cost`,
`completion_cost`, `total_cost` (and `prompt_token_details`,
`completion_token_details`, `prompt_cost_details`,
`completion_cost_details`), all optional, without saying whether they are
the run's own or aggregated (`schemas.py › Run`; a project's
`TracerSessionResult` carries the same totals). LangSmith's documentation
says which: the trace tree "displays the total usage for the entire
trace, aggregated values for each parent run and token and cost
breakdowns for each child run" (docs.langchain.com/langsmith/cost-tracking,
read 2026-10-28); tokens and automatic costs come from runs with
`run_type="llm"` (a run needs it for "token/cost display",
docs.langchain.com/langsmith/log-llm-trace); and its trace query API
returns a root run with "trace-wide aggregates (`total_tokens`,
`total_cost`, `first_token_time`)" (…/smith-api/runs/query-traces).
Costs sent on other runs (a tool's `usage_metadata.total_cost`) are shown
by LangSmith as "Other" costs.

**orrery.** Every run read (`GET /runs/{id}`, `POST /runs/query`,
`/api/v1` run summaries and details, thread turns, trace-tree skeletons)
returns in those six fields the sums over the **model runs** (`llm`,
`embedding`) of the run's subtree, the run itself included; a **root run**
returns its whole trace's totals (every model run of the trace, orphans
whose parents never arrived included), which equals `TraceTree.total_*`.
A field is `null` when no contributing model run has it (unknown, never 0).
A run's subtree is found through the ancestors its stored `dotted_order`
names (LangSmith runs, even when some are not stored), else through the
chain of stored `parent_run_id`s, followed up to 512 levels (OTLP runs).
The runs filter and sort (`gt(total_tokens, N)`, `sort` by `total_tokens`
or `total_cost`) compare the same rolled-up values, so
`and(eq(is_root, true), gt(total_tokens, N))` selects traces by their
totals.

- Only model runs contribute (data-model 9's no-double-counting rule): a
  chain that repeats its child's `usage_metadata` adds nothing, and costs
  reported on non-model runs (LangSmith's "Other" costs) are shown in that
  run's `usage_details` but not summed into its ancestors or the trace.
  This differs from LangSmith, which adds them.
- The run's own reported usage stays available: `usage_details` (and the
  `prompt_token_details` / `completion_token_details` / `*_cost_details`
  derived from it) are the run's own, never rolled up. `first_token_time`
  is the run's own too.
- Project and stats totals (`StatsBucket`, LangSmith session stats) are
  sums over model runs, unchanged by rollups.
- **Very large traces.** A root run's totals, and `TraceTree.total_*`
  of a tree capped at 50,000 runs, are summed over every run of the
  trace (tested past the cap). The subtree sums of other runs read at
  most 50,000 runs of a trace (by run id): in a larger trace a run's
  subtree may miss model runs past them.

## 10. Annotation queues (P1)

**Served in milestone 2b; exercised through both pinned SDKs.**

Sources: Python `client.py` annotation queue methods and JS `client.js`
`createAnnotationQueue`, `readAnnotationQueue`, `listAnnotationQueues`,
`updateAnnotationQueue`, `deleteAnnotationQueue`, `addRunsToAnnotationQueue`,
`listRunsFromAnnotationQueue`, `getRunFromAnnotationQueue`,
`deleteRunFromAnnotationQueue` and `getSizeFromAnnotationQueue`.

| Method and path | Request | Response |
| --- | --- | --- |
| `POST /annotation-queues` | `{id?, name, description?, rubric_instructions?, rubric_items?}`; SDKs generate `id` | **200** queue; **409** taken name/id within the workspace. |
| `GET /annotation-queues` | Repeated `ids`, `name`, `name_contains`, `limit` (1–100), `offset` | **200** array, newest first. |
| `GET /annotation-queues/{id}` | | **200** queue; **404** missing or foreign. |
| `PATCH /annotation-queues/{id}` | Optional `name`, `description`, `rubric_instructions`, `rubric_items` | **200** queue, unchanged omitted fields; nullable text may be cleared. |
| `DELETE /annotation-queues/{id}` | | **204**; deletes rubric and membership, keeps feedback. |
| `POST /annotation-queues/{id}/runs` | Array of run UUIDs, 1–1,000 | **200** `{}`; duplicate members are unchanged. |
| `POST /annotation-queues/{id}/runs/by-key` | Array of `{run_id, session_id, start_time, source_proposed_example_id?}` | Same result; lookup hints must agree with the stored run; proposed-example hints are accepted but not persisted. |
| `GET /annotation-queues/{id}/runs` | `status?`, `limit` (1–100), `offset` | **200** run array, oldest added first. |
| `GET /annotation-queues/{id}/run/{index}` | Zero-based index | **200** run; **404** beyond the queue. |
| `DELETE /annotation-queues/{id}/runs/{id}` | Item id or run id | **204**; item-id match takes priority and at most one member is removed. |
| `GET /annotation-queues/{id}/size` | | **200** `{size}` counting pending items. |

A queue is `AnnotationQueueWithDetails`: `id`, `name`, `description`,
`created_at`, `updated_at`, `tenant_id` (workspace), `rubric_instructions`,
`rubric_items`, `queue_type: "single"`, `reservation_minutes`. Rubric keys
must already have workspace feedback configs. On SDK create and update,
`is_required: null` is accepted like an omitted flag and normalized to
`false`; responses always return a boolean. Settings and review
semantics are [ADR 0018](../adr/0018-annotation-queue-reservations-and-reviews.md).

Queue runs have the ordinary run fields plus `queue_run_id` (membership
id), `added_at` and `last_reviewed_time`. `needs_my_review` selects pending
items; `needs_others_review` selects pending items held by another reviewer
with an unexpired reservation; `completed` includes completed and skipped
items. SDK run lists omit thread items. All ids are workspace-scoped;
foreign ids answer **404**. Invalid input is **422** and reference failures
are **404**, with the usual JSON `detail`.

The SDKs do not expose a queue review-submission method. Reserve and submit
through `/api/v1/annotation-queues/...`; read the resulting app feedback
through either SDK. Ordinary SDK feedback creation does not mark queue items.

### 10.1 Remaining P2 features

Prompt hub (`/repos`, `/commits`, `/likes`, `/settings`, hub directories),
presigned feedback tokens, comparative experiments, `/runs/stats`, sharing and `/public`
endpoints, insights (`/sessions/{id}/insights`, `/workspaces/current/secrets`),
the v2 (SmithDB) resources under `/v2/...` and `/v1/platform/...` other than
the dataset-examples endpoints in 7.2, agent addressing (`address`,
`/agents`), sandboxes, and replicas (`LANGSMITH_RUNS_ENDPOINTS`, which are
plain extra destinations and need nothing from the server).

Every such path, and every method a served path does not implement, is
answered **501** with a JSON `detail`: `POST /runs/stats`
(`get_run_stats`), `POST /runs/group` (JS `listGroupRuns`) and
`POST /runs/rules` share the path of `GET /runs/{run_id}`, and
`DELETE /runs/{run_id}` its method set, so they would otherwise get an
empty 405 that the SDKs report without a reason.

## 11. JS SDK differences (summary)

| Topic | Python 0.14.13 | JS 0.11.2 |
| --- | --- | --- |
| Compression | zstd frame, `X-Pre/Post-Compressed-Size` | gzip stream, `Transfer-Encoding: chunked`; retries once buffered on 422 |
| Coalescing | not in zstd mode | post+patch in one batch merged into one `post` |
| Timestamps | ISO 8601 strings | `start_time` string, `end_time` epoch ms number (observed) |
| Part content type | `application/json` + per-part `Content-Length` | `application/json; length=<n>` |
| Examples create | multipart if flag on, else JSON `/examples/bulk` | **multipart only** (throws if the flag is off) |
| Non-batch `POST /runs` 409 | ignored | raised to the caller |
| Feedback batching | needs `version` ≥ 0.8.10 and `trace_id` | needs `trace_id` and `run_id` |
| Project create | sends a client `id` | no `id` |
| Run ids | UUIDv7 from start time | UUIDv7 with a counter |

## 12. Contract tests

The end-to-end suite (`python/e2e`, `just e2e`) must pin `langsmith` and the
JS SDK at the versions above and cover, against a real orrery:

1. `@traceable` nested runs with zstd multipart (Python) and gzip streaming
   (JS); the merged runs read back through `GET /runs/{id}` and
   `/api/v1`, including `usage_metadata` tokens.
2. Fallback: an orrery configured with `use_multipart_endpoint: false` still
   ingests through `/runs/batch`.
3. `auto_batch_tracing=False` with `POST /runs`, `PATCH /runs/{id}` and a
   duplicate `POST /runs` (409 ignored by Python), and a manual
   `create_run(..., parent_run_id=…)` without `trace_id`/`dotted_order` that
   lands in its parent's trace.
4. Project create/read/update/list, including 409 on a duplicate name and
   null-ignoring PATCH.
5. Dataset and example create/list/read/delete through multipart from both
   SDKs, `as_of` reads and tags.
6. `evaluate()` with an orrery-side LLM judge via OpenRouter (skips without
   `OPENROUTER_API_KEY`): experiment project, `reference_example_id`, the
   `evaluators` project, feedback with `__run`, summary feedback, the final
   PATCH, and `evaluate()` on the existing experiment through
   `/runs/query`. Python `evaluate()` and `aevaluate()` and JS
   `evaluate()`, with a target calling OpenRouter, a client-side LLM judge
   calling OpenRouter, a code evaluator, a summary evaluator and
   `num_repetitions=2`, read back through the SDKs and through
   `/api/v1/experiments` and `/api/v1/experiments/compare`; a taken
   experiment name retried with a suffix; and `evaluate()` on an
   existing experiment of more root runs than one `/runs/query` page.
   `get_test_results` itself is not called: it needs pandas, whose numpy
   dependency carries 0BSD, which the license policy (ADR 0009, ADR 0011)
   does not list; the test makes the reads it makes instead.
   The orrery-side judge (`python/e2e/tests/test_online_evaluation.py`):
   a dataset rule whose LLM judge (a provider credential holding the
   OpenRouter key, called through the LLM proxy) scores the root runs of
   an SDK `evaluate()` experiment with the examples' reference outputs;
   its feedback points at a readable evaluator run in `evaluators`
   (`feedback_source.metadata.__run`, the judge's call with tokens and
   cost) and shows in `/api/v1/experiments/compare`.
7. Distributed tracing: a child posted from a second process before its
   parent.
8. `create_run(..., project_name="X")` followed by a batched
   `update_run(run_id, trace_id=…, dotted_order=…, outputs=…)` without a
   project, in the same and in separate batches: one run, in X, finished.
9. `list_runs` and `read_run` from the Python SDK on a project ingested
   through OTLP (including the SDK's own OTel mode) and on a run whose end
   arrived before its start: every row validates, `dotted_order` reflects
   the parent chain.
10. Attachments with authentication enabled: an example attachment through
   `read_example` / attachment-aware `evaluate()` and a run
   attachment through `read_run` / `list_runs`, from both SDKs, read back
   byte for byte; a tampered or expired token gets 403. Python 0.14.13
   automatically requests attachments when the target accepts an
   `attachments` argument (there is no `include_attachments` keyword on
   `evaluate`); JS 0.11.2 uses `includeAttachments: true` and passes them
   as the second target argument, `{attachments}`. Python's two-repetition
   contract test uses `max_concurrency=1`: the pinned SDK shares a reader
   between repetitions and rewinds it after each target; concurrent reads
   can observe an exhausted stream. JS repetitions run concurrently. Both
   tests download a 70 KiB attachment and verify target outputs and example
   references through the SDK.
11. JSON edge cases from both SDKs: a string with a lone surrogate (JS, cut
   by UTF-16 index) and a NUL character (Python) in run inputs, example
   inputs and metadata; the other operations of the same batch are stored,
   JS keeps streaming (no 422), and the values read back with U+FFFD for the
   lone surrogate and the NUL intact in payloads.
12. Feedback from both SDKs: batched (`feedback.*` parts) and direct
   (`POST /feedback`) creates, `read_feedback`, `list_feedback` by run,
   key and source, `update_feedback`, `delete_feedback`; feedback sent
   before its run and then found with a `list_runs` feedback filter;
   project-level feedback and the session's feedback stats; a key's
   config set by its first feedback and enforced (422); and a tiny LLM
   judge through OpenRouter whose verdict is model feedback pointing at
   the judge's run (skips without `OPENROUTER_API_KEY`).
13. Annotation queues and feedback configs from both SDKs: queue CRUD,
   rubric descriptions, adds by ids and by full RunKey, membership pages,
   index reads, removal, native reservation/submission and SDK feedback
   readback; config create/list/update/delete, identical and conflicting
   creates, rubric-use deletion conflicts, and JS camelCase config on
   feedback creation with enforcement.
