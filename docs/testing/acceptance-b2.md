# Campaign B-2 acceptance additions

This branch adds clause-level acceptance assertions, with each criterion and
polarity recorded in `tests/registry/existing-tests/`. A passing clause is not
proof of the entire criterion or of another Verify layer. In particular, an
in-process router backed by real databases is integration (`I`), not black-box
(`BB`), SDK end-to-end, static audit, load or chaos verification. No campaign
row is activated merely by adding an assertion mapping.

## Native credential and worker APIs

Ten integration tests in `crates/orrery-api/tests/acceptance_{credentials,keys,worker}.rs`
passed against real ClickHouse and Postgres on the isolated `orrery-w2` stack:

- Credentials: inclusive model, URL, request-rate and token-rate limits;
  adjacent invalid values and wrong types leave stored rows unchanged.
  A conflicting rename plus secret rotation preserves metadata and the old
  decryptable secret. Metadata reads work without a master key; a connection
  test requires one. Connection tests refuse loopback, private and metadata
  addresses through the egress policy without contacting a provider.
- Keys: rejected creation leaves the key inventory unchanged. A warmed cache
  still rejects a different secret with the same valid prefix, and revocation
  persists and immediately rejects native and LangSmith reads.
- Workers: every lease field has lower/upper and wrong-type refusal coverage;
  inclusive limits return the expected jobs and exclude unrequested kinds.
  Heartbeat bounds and stale worker/attempt reports preserve the stored lease.
  Exactly 64 KiB of result JSON succeeds; one byte more fails without mutation.
  Error and Retry-After limits are checked with stored-state readback, and late
  terminal reports cannot overwrite the result.

Verification:

```sh
set -a; source deploy/.env; set +a
cargo test --workspace --locked acceptance_ -- --ignored
```

The egress assertion initially expected the word `egress` in the refusal text;
the service correctly returned `not public`. The corrected test asserts that
reason, `ok=false`, null provider status and no secret. This was a test-authoring
error, not a product finding.

## Scope and exclusions

Decision-affected criteria from `spec-gap-proposals.md` are excluded, including
ranges and the F-GRANT/F-DEL families. Existing tests and their mappings for those
criteria remain unchanged. Architectural behavior is not changed by this work.

The initial assertion-presence table was:

| Priority | Total | Positive only | Negative only | Both | None |
| --- | ---: | ---: | ---: | ---: | ---: |
| P0 | 408 | 143 | 59 | 96 | 110 |
| P1 | 289 | 98 | 21 | 56 | 114 |

After the native API additions:

| Priority | Total | Positive only | Negative only | Both | None |
| --- | ---: | ---: | ---: | ---: | ---: |
| P0 | 408 | 141 | 59 | 100 | 108 |
| P1 | 289 | 98 | 21 | 56 | 114 |

The stricter campaign execution gate remains unsatisfied: these mappings retain
clause scope and do not claim full criteria, every Verify layer or both polarities
where only refusal is meaningful.

## Ingest and read consistency

Three further integration tests pass: multipart post/patch ordering in either
wire order; whole replacement and clearing of objects, arrays and metadata;
and independent runs with the same ID in two workspaces. The last test does
not claim the project/example ID clause of MRG-030.

Nine black-box cases pass through actual HTTP listeners, with real Python
LangSmith SDK reads: immediate visibility after 202, unknown project IDs,
duplicate batch/multipart creates, project-ID precedence, ignored client
address/future fields, 1,024/1,025-byte and NUL project names, 100-run query
page caps, and native cursor traversal during new arrivals. The current SDK
has `close()` but no context-manager protocol; tests use `contextlib.closing`.

```sh
set -a; source deploy/.env; set +a
cargo test --workspace --locked --test acceptance_ingest -- --ignored
scripts/e2e.sh e2e/tests/test_acceptance_ingest.py
```

The e2e script also ran all 12 existing JavaScript SDK tests successfully,
including its existing real OpenRouter evaluation. No provider call was added
by these new tests.

After the ingest additions:

| Priority | Total | Positive only | Negative only | Both | None |
| --- | ---: | ---: | ---: | ---: | ---: |
| P0 | 408 | 143 | 59 | 106 | 100 |
| P1 | 289 | 99 | 22 | 58 | 110 |

## Queue lifecycle model

`crates/orrery-queue/tests/acceptance_model.rs` passes 12 deterministic seeds
of 96 operations each against real Postgres (1,152 operations plus final
completion checks). An independent five-state model predicts lease, heartbeat,
retryable/nonretryable failure, cancellation, manual retry, expiry/reaping and
wrong-worker completion. Every step reads the stored row, lease hash presence,
reservation, holder and expiry, and checks every previously issued job key.
Refused operations preserve the entire row. Final success cannot be overwritten,
retried or cancelled. Every operation is exercised more than 100 times.

The seed and step identify a reproducible failure. No new dependency was added;
this is seeded integration coverage, not a claim of a shrinking property-test
framework, load, or wall-clock boundary verification. Explicit test helpers
make only this test's rows eligible or expired.

```sh
set -a; source deploy/.env; set +a
cargo test --workspace --locked --test acceptance_model -- --ignored
```

## Worker settings and finding B2-WRK-001

Twelve parameterized Python unit cases verify all six numeric worker setting
ranges at both endpoints, immediately outside each endpoint, and with fractional
or boolean text. Errors name the setting and do not expose the fake worker token.
This adds both polarities for LIM-053 at its required PU layer.

**B2-WRK-001 (WRK-018): malformed usage escapes the proxy adapter.** A 200 chat
completion with otherwise valid `choices` and one of these usage values raises
a raw exception instead of the documented nonretryable `FatalError`:

- `{"prompt_tokens": "not-a-number"}`: `ValueError`;
- `[1]`: `AttributeError`;
- `{"completion_tokens": {"invalid": 1}}`: `TypeError`.

Reproducer: `ProxyProvider.chat()` with the local `httpx.MockTransport` in
`python/worker/tests/test_acceptance_worker.py`. No real provider is contacted.
All three cases are `xfail(strict=True)` naming B2-WRK-001 and restricted to
those exception types. They have **no passing assertion mappings**; an eventual
fix makes them XPASS and fails the suite until the marker is removed. This
finding concerns adapter error classification; worker process failure, retry,
or secret disclosure is not claimed.

```sh
uv run --directory python --locked pytest worker/tests/test_acceptance_worker.py -rx
```

Result: 12 passed, 3 expected failures. Product code is unchanged.

## Native HTTP limits

Eleven live HTTP cases pass for LIM-001, LIM-026, LIM-038 and LIM-045:
1,048,576-byte JSON accepted versus one byte more refused with no dataset
created; list limits 1/200 accepted versus 0/201/-1/noninteger refused;
128-character request IDs retained versus empty/129-character IDs replaced;
and credential connection-test token limits admitted at 1/4,096 and refused
at 0/4,097/wrong type without adding jobs. Accepted credential-test values reach
the private-address egress refusal, so no upstream provider is contacted.
Only each parameter case's actual polarity is mapped.

```sh
scripts/e2e.sh e2e/tests/test_acceptance_limits.py
```

Result: 11 passed, followed by all 12 existing JS tests passing.

## OTLP transport agreement

The exact same finished parent/chat spans, produced once by the OpenTelemetry
SDK, are exported through HTTP protobuf, HTTP JSON and gRPC into three distinct
workspaces. The customer-visible run fields and inline payloads agree across
transports, with explicit expected model, usage, input/output and parent values.
A second export through each transport increases physical event count from one
to two and preserves those fields. The comparison deliberately excludes project
routing and first/last receive diagnostics, which belong to each delivery.
These are positive BB assertions for OTLP-048 and the customer-field clause of
OTLP-022, not evidence for arbitrary malformed transport inputs.

```sh
scripts/e2e.sh e2e/tests/test_acceptance_otlp.py
```

Result: the new case passed, followed by the existing JS SDK suite.

## Dataset SDK behavior

Eight more live cases pass: all three dataset data types preserve schemas and
transformations without enforcing them on examples, including after a schema
change; SDK detail/list distinguish null outputs from an empty object and retain
the required split metadata; empty attachment URL maps are returned; dataset,
example and version list limits/offsets accept inclusive bounds and refuse their
adjacent invalid values while example contents and counts remain unchanged.

```sh
scripts/e2e.sh e2e/tests/test_acceptance_datasets.py
```

Result: 8 passed. DST-003 and LIM-028 are recorded as BB; DST-028 uses E2E-PY
because its assertions explicitly validate Python SDK example objects. Missing
integration verification for these multi-layer criteria is not inferred away.

## Role coverage and repeated-run isolation

Four cases launch separate `all`, `api`, `ingest` and `worker` binaries, verify
`/langsmith/info` capabilities through their own listeners, check the response
body for unsupported run-read roles, then terminate and reap each process.
The API role receives the existing e2e URL-signing key from the environment,
as required by its startup contract. No secret is copied to a file or emitted.
Dedicated child listeners use ports 42080/42081.

```sh
scripts/e2e.sh e2e/tests/test_acceptance_roles.py
```

Result: 4 passed. The initial API-role attempt omitted its required signing-key
configuration; correcting the test setup made it pass. This is not a product bug.

A combined repeat run exposed another test setup issue: the e2e script creates
a fresh master key on every invocation, so a credential test cannot reuse the
default workspace's old wrapped key. The test now creates a fresh workspace
before storing its fake credential. All 29 new ingest/limit/OTLP/dataset cases
passed together after that correction, followed by all 12 JS SDK tests.
