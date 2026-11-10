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
Decision D23 later added compaction as a ninth operation (QUE-026): a
compacted job refuses every transition and keeps its identity, and its sequence
goes on with a fresh key; each sequence's final success is compacted too.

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
These three cases were `xfail(strict=True)` until the fix in `049f3fc`, and are
now normal regressions with passing assertion mappings. This
finding concerned adapter error classification; worker process failure, retry,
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
Dedicated child listeners take free ports of the stack's lane.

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

## Final scope and remaining work

This section is the closing state of `campaign/acceptance`. The first increment
above added 62 cases; [the continuation](acceptance-b2-continuation.md), batches
1 to 51, added the rest. The sections above keep their own counts as a history.

The inventory grew from 1,210 to 1,458 runner-discovered tests: Rust 769 to 849,
pytest 428 to 594 (e2e 49 to 177), Node 12 to 14, UI unchanged at 1. Of these,
1,085 carry a reviewed mapping and 373 carry none. No runtime code or dependency
changed; the only edit to a source file outside `tests/` declares the
`#[cfg(test)]` module `place_acceptance` in `orrery-ingest`.

Assertion presence before and after the whole branch:

| Priority | Total | Positive only before → after | Negative only before → after | Both before → after | None before → after |
| --- | ---: | ---: | ---: | ---: | ---: |
| P0 | 408 | 143 → 48 | 59 → 12 | 96 → 311 | 110 → 37 |
| P1 | 289 | 98 → 100 | 21 → 22 | 56 → 61 | 114 → 106 |

P1 changed only in the first increment: the continuation worked on P0 and has no
P1 closure. The final counts split by whether a criterion was in scope. The
decision-affected rows are the 99 IDs listed below plus CFG-002, FAM-004, FAM-005
and FAM-006, which this branch deliberately left alone:

| Priority | Scope | Total | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| P0 | Eligible | 344 | 17 | 5 | 300 | 22 |
| P0 | Decision-affected | 64 | 31 | 7 | 11 | 15 |
| P1 | Eligible | 251 | 84 | 21 | 52 | 94 |
| P1 | Decision-affected | 38 | 16 | 1 | 9 | 12 |

**B-2 is not fully closed.** These are clause-presence counts, not completed
criteria. Both polarities do not prove every clause or every Verify layer.
The execution-evidence gate still reports all 408 P0 and 289 P1 criteria
missing because no full campaign acceptance result set is submitted. Existing
coverage and the new tests must not be relabeled as that stronger result.

### Product findings

The branch recorded six findings across ten strict expected failures. All six
were fixed after it merged, and their cases are normal regressions with passing
mappings for the refused behaviour: B2-WRK-001 in `049f3fc`, B2-GOV-001 in
`16ed9f3`, B2-OPS-001 in `58f2cf0`, B2-LIM-001 in `63e957d`, B2-API-001 in
`b4107c4` and B2-RULE-001 in `34aeaed`. The table keeps what was observed, and
its `--runxfail` flags no longer apply.

| Finding | Criterion | Wrong behaviour | Cases | Repro |
| --- | --- | --- | ---: | --- |
| B2-WRK-001 (F-008) | WRK-018 | Malformed `usage` in a 200 completion raises `ValueError`, `AttributeError` or `TypeError` from `ProxyProvider.chat()` instead of `FatalError` | 3 | `uv run --directory python --locked pytest worker/tests/test_acceptance_worker.py --runxfail` |
| B2-LIM-001 (F-015) | LIM-009 | A 65,537-byte multipart envelope answers 202 and persists the run instead of 422 | 1 | `scripts/e2e.sh --runxfail -k acceptance_multipart_envelope_boundary` |
| B2-API-001 | API-010 | Native project and dataset PATCH with `{"name":null,"description":"must-not-apply"}` answers 200 and persists the description instead of 400 | 2 | `scripts/e2e.sh --runxfail -k acceptance_merge_patch_nullability_boundary` |
| B2-OPS-001 | OPS-004 | `CUSTOM /acceptance-not-a-route` with `x-request-id` answers an empty 404 without that header | 1 | `scripts/e2e.sh --runxfail -k acceptance_root_fallback_keeps_request_id` |
| B2-GOV-001 | GOV-002 | `check_dependencies.check` accepts `litellm:latest` in a Dockerfile and a Compose file | 2 | `uv run --directory python --locked pytest tools/tests/test_acceptance_governance.py --runxfail -k forbidden_deployment` |
| B2-RULE-001 | LIM-043 | A backfill ending 30 seconds in the future answers 202 and persists the end time, because the handler allows 60 seconds | 1 | `scripts/e2e.sh --runxfail -k acceptance_backfill_refuses_a_near_future` |


### Remaining gaps

These eligible criteria still have **no mapped assertion**. This is not a complete
missing-clause list; regenerate `just registry` and inspect
`target/registry/matrix.json` for all single-polarity and missing-layer details.

- **P0 (22)**: API-019, AQ-001, CFG-017, CFG-019, CMP-066, FAM-001, FAM-002, FAM-003, GOV-002, GOV-004, GOV-005, GOV-008, ING-058, LIM-013, LIM-039, OFF-010, OPS-013, OPS-014, OTLP-049, RUN-001, RUN-002, SEC-007.
- **P1 (94)**: API-017, AQ-002, AQ-004, AQ-008, CFG-015, CMP-003, CMP-009, CMP-012, CMP-014, CMP-015, CMP-016, CMP-017, CMP-018, CMP-019, CMP-020, CMP-021, CMP-022, CMP-023, CMP-024, CMP-027, CMP-029, CMP-043, CMP-044, CMP-045, CMP-046, CMP-047, CMP-048, CMP-052, CMP-064, CMP-065, CMP-067, CST-022, DST-017, DST-020, DST-033, DST-037, DST-039, EVL-029, EXP-020, EXP-022, FBK-026, GOV-009, GOV-010, LIM-010, LIM-017, LIM-018, LIM-019, LIM-020, LIM-021, LIM-022, LIM-023, LIM-024, LIM-025, LIM-029, LIM-030, LIM-031, LIM-032, LIM-033, LIM-034, LIM-035, LIM-036, LIM-037, LIM-041, LIM-044, LIM-046, LIM-047, LIM-048, LIM-049, LIM-050, LIM-052, LLM-016, LLM-017, MRG-027, OFF-005, OFF-021, OFF-026, OFF-027, OFF-028, OFF-036, OFF-037, OFF-038, OFF-039, OPS-017, OTLP-013, QRY-033, QRY-043, QRY-044, QUE-010, QUE-025, SEC-009, SEC-011, THR-005, THR-008, WRK-026.

Eligible criteria with one polarity:

- **P0 negative only (5)**: EVL-012, OPS-016, OTLP-011, SEC-001, SEC-002.
- **P0 positive only (17)**: API-010, CFG-012, EVL-010, EVL-013, EVL-031, ING-015, ING-056, LIM-009, OFF-011, OPS-007, OTLP-007, OTLP-020, OTLP-039, QRY-046, SEC-005, WRK-010, WRK-015.

The P1 single-polarity rows (84 positive only, 21 negative only) are listed in
the same matrix. AQ-001 and RUN-001 are conditional pre-implementation
placeholders; their features are now implemented, so no 501 assertion is invented.
The open P0 rows are mostly the family generators (FAM-001 to FAM-003), schema
fuzzing and raw grammar (API-019, ING-058, OTLP-049) and chaos layers (CFG-017,
CFG-019, CMP-066, LIM-039, OFF-010, OPS-013, OPS-014). Suites on
`campaign/security` and `campaign/robustness-2` are outside this inventory, and
nothing here claims or discounts them.

### Decision-affected exclusions

All 99 criterion IDs referenced as affected in `spec-gap-proposals.md`
(including ranges), plus the F-GRANT/F-DEL families, were skipped. Existing
assertions on them were not edited. The continuation's decision-exclusion
correction adds CFG-002 and FAM-005 (F-ROLE), and FAM-004 and FAM-006 expand
the two families. These are the 99 IDs:

- AQ-003, AQ-005, AQ-006, AQ-007.
- BYK-002, BYK-008, BYK-012.
- CST-001, CST-002, CST-003, CST-006, CST-008, CST-011, CST-015, CST-017, CST-018.
- DST-018, DST-019.
- EVL-006, EVL-007, EVL-015, EVL-016, EVL-017, EVL-019, EVL-027, EVL-028, EVL-030.
- EXP-004, EXP-005, EXP-009, EXP-013, EXP-014.
- FBK-002, FBK-003, FBK-007, FBK-022.
- ING-040, ING-041.
- LIM-014, LIM-015, LIM-016, LIM-051.
- LLM-002.
- MRG-002, MRG-003, MRG-004, MRG-012, MRG-013, MRG-014, MRG-017, MRG-018, MRG-019, MRG-021, MRG-023, MRG-024, MRG-025, MRG-026, MRG-031, MRG-033, MRG-034, MRG-039, MRG-040.
- OFF-001, OFF-006.
- QRY-009.
- QUE-001, QUE-012, QUE-013, QUE-015, QUE-020, QUE-021, QUE-026.
- RUN-003, RUN-004, RUN-005, RUN-006, RUN-007.
- SEC-013.
- STA-001, STA-002, STA-003, STA-004, STA-006, STA-009.
- TEN-004, TEN-005, TEN-006, TEN-009, TEN-011, TEN-012, TEN-013, TEN-021.
- THR-001, THR-002, THR-003, THR-004, THR-007.
- WRK-008, WRK-009.

### Closing verification record

Run from this worktree at `0fcdc32`, with `deploy/.env` selecting the isolated
`orrery-w2` stack and ports 42000-42999:

- `just check`: passed, including 411 pytest passed, 1 platform skip, 177 e2e
  deselected, 5 strict expected failures, and 1 vitest case.
- `just registry`: passed with the coverage table above.
- Runner discovery (commands in the first-increment record below), then
  `verify-discovery`: cargo 849, pytest 594, node 14, vitest 1.
- `scripts/test-integration.sh --test-threads=2`: all 319 ignored workspace tests
  passed against real ClickHouse, Postgres and SeaweedFS. This covers every crate
  the branch's tests touch: `orrery-api`, `-blob`, `-core`, `-ingest`, `-llm`,
  `-meta`, `-queue` and `-storage`, plus `orrery-server`.
- `scripts/e2e.sh -k acceptance -rxX`: 123 passed, 5 strict expected failures
  (B2-LIM-001, B2-API-001 twice, B2-OPS-001, B2-RULE-001), then all 14 JavaScript
  SDK tests passed, including one real OpenRouter evaluation.
- `uv run --directory python --locked pytest worker/tests/test_acceptance_worker.py tools/tests/test_acceptance_governance.py -rx`:
  15 passed, 5 strict expected failures (B2-WRK-001 three times, B2-GOV-001 twice).
- `docker compose -p orrery-w2 -f deploy/docker-compose.yml down -v`: removed the
  stack; no container or volume of that project remains.

The 49 pre-B-2 Python e2e tests are not selected by `-k acceptance` and were not
run in this closing pass. The strict expected failures confirm that each finding
still reproduces at this revision; `--runxfail` itself was not rerun here.

### First-increment verification record

All commands below were run from this acceptance worktree. `deploy/.env`
selects `COMPOSE_PROJECT_NAME=orrery-w2`, ClickHouse 42123/42000, Postgres
42432, S3 42333, HTTP 42484/42485 and gRPC 42317/42318. Role-specific child
servers use 42080/42081. No main-checkout build or write was performed.

- `scripts/test-integration.sh --test-threads=2`: all 282 integration tests
  passed against real ClickHouse, Postgres and SeaweedFS.
- `scripts/e2e.sh e2e/tests/test_acceptance_ingest.py e2e/tests/test_acceptance_limits.py e2e/tests/test_acceptance_otlp.py e2e/tests/test_acceptance_datasets.py`:
  29 passed, then all 12 existing JS SDK tests passed.
- `scripts/e2e.sh e2e/tests/test_acceptance_roles.py`: 4 passed, then all
  12 existing JS SDK tests passed; all four child binaries exited cleanly.
- `uv run --directory python --locked pytest worker tools/tests/test_registry.py`:
  143 passed, one existing Linux-only skip, three B2-WRK-001 expected failures.
- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`,
  `cargo test --workspace --locked`: passed before Rust test commits (501
  unit/doc tests; integration tests are deliberately ignored by that command).
- `uv run --directory python --locked ruff check`, `uv run --directory python --locked ruff format --check`,
  `uv run --directory python --locked mypy`, and relevant pytest package suites:
  passed before Python test commits.
- `just registry`: passed; the before/after table above comes from its reviewed
  assertion inventory, not from test-name inference.

- `just check`: passed after all test additions, including formatting, lint,
  type checking, license/security audits, unit tests and Rust/UI builds.
- Runner discovery was refreshed with these commands, all successful:

  ```sh
  cargo test --workspace --locked -- --list > target/registry-cargo-list.txt 2>&1
  uv run --directory python --locked pytest --collect-only -q -o addopts='--import-mode=importlib --strict-markers' > target/registry-pytest-list.txt 2>&1
  node --disable-warning=LANGSMITH_DEPRECATED_READ_RUN --test --test-name-pattern='^$' --test-reporter=tap js/e2e/tests/*.test.mjs > target/registry-node-list.txt 2>&1
  pnpm --dir ui exec vitest list --json > target/registry-vitest-list.json
  uv run --directory python --locked python -m tools.registry verify-discovery --cargo-list ../target/registry-cargo-list.txt --pytest-list ../target/registry-pytest-list.txt --node-list ../target/registry-node-list.txt --vitest-list ../target/registry-vitest-list.json
  ```

  The discovery audit passed: cargo 783, pytest 476, node 12, vitest 1.
- `docker compose -p orrery-w2 -f deploy/docker-compose.yml down -v`:
  removed the isolated stack and its volumes. Subsequent project-label checks
  found no containers or volumes; `lsof` found no listeners on any of the ten
  isolated database, S3, e2e or role-test ports. All started child servers were
  terminated and reaped.
- `git diff --check`: passed.

No claim is made that the entire existing Python e2e suite was run; the exact
selected files and the script's JS follow-up are listed above.
