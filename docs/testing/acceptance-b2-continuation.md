# Campaign B-2 continuation

This continues the approved increment in [acceptance-b2.md](acceptance-b2.md).
The same 99 decision-affected IDs and F-GRANT/F-DEL families remain excluded.
F-008 is the coordinator's identifier for B2-WRK-001 / WRK-018; the three
strict expected failures remain until the product implementer's fix arrives.
No product code is changed here.

A criterion is counted as newly closed in the tables below when its reviewed
assertion inventory gains its missing polarity. This does not assert that all
clauses or Verify layers have campaign execution evidence. Positive controls
and refusal/adversarial cases are mapped separately and only where asserted.

## Batch 1: key lifecycle and envelope authentication

Seven new cases cover expiry one microsecond before, exactly at and after the
deadline; successful native/LangSmith/OTLP HTTP authentication; rejection of an
expired key; one-time key disclosure; revocation without modifying unrelated
keys; and real Postgres notifications for expiry/revocation/deletion. Last-use
updates and rolled-back revocations have no notification within the observation
window, and rollback preserves the row. The notification check is an integration
test, not a proof about arbitrarily delayed messages.

Cryptographic unit cases use independent fixed SHA-256 vectors, reject key
lengths 31/33 (and 0/64), reject a wrong master/workspace, flip every byte of the
wrapped key and nonce, and verify that swapping the nonces of two encryptions
of the same secret cannot decrypt either ciphertext. All originals round-trip.
No new dependency is required.

Newly both-polarity P0 criteria (9): TEN-008, KEY-002, KEY-003, KEY-004,
KEY-005, KEY-006, BYK-001, BYK-003, BYK-006.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Approved baseline | P0 | 145 | 59 | 112 | 92 |
| Approved baseline | P1 | 100 | 22 | 61 | 106 |
| Batch 1 (+9) | P0 | 139 | 56 | 121 | 92 |
| Batch 1 | P1 | 100 | 22 | 61 | 106 |

Validation commands (all run from the acceptance worktree, with the isolated
`deploy/.env` sourced for direct integration commands):

```sh
cargo test -p orrery-api --test acceptance_key_lifecycle -- --ignored
cargo test -p orrery-meta --test acceptance_key_notices -- --ignored
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
just registry
```

The first two commands passed 3 and 1 integration cases respectively; the three
crypto cases run in the workspace unit suite. No product finding in this batch.

## Batch 2: provider transport and proxy separation

Two real-store/router cases use owned local HTTP providers on free ports.
They verify exact 256-byte response acceptance and 257-byte refusal, a response
body that stalls beyond the deadline, 307 redirects without a follow-up call,
401/500 status mapping with provider-body canaries absent, and the unchanged
successful JSON with stored 3/2 token usage. Forwarded nested/custom request
fields are checked; job credentials and unrelated caller headers cannot reach
the provider. The direct connection-test route succeeds through the same
allowlisted provider. Both provider tasks are aborted and awaited before cleanup.

Newly both-polarity P0 criteria (6; cumulative 15): LLM-003, LLM-004,
LLM-006, LLM-007, LLM-008, LLM-013. This is integration evidence, not
controlled public DNS/TLS or chaos coverage.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 2 (+15 cumulative) | P0 | 137 | 52 | 127 | 92 |
| Batch 2 | P1 | 100 | 22 | 61 | 106 |

`cargo test -p orrery-api --test acceptance_proxy -- --ignored`: 2 passed.
`cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, and `just registry`: passed.
No product finding in this batch.

## Batch 3: OTLP decoder and normalization controls

Nine cases cover invalid/empty higher-priority attributes, conflicting run-type
sources, malformed payload JSON retained as text, missing payload fallbacks,
handled exceptions, submicrosecond truncation, malformed IDs beside a valid span,
wrong JSON types scoped to the offending spans, and UTF-8 decoding. A proptest
case generates valid protobuf messages and verifies exact decoded content and
normalized names/attributes. Pure decoding tests are recorded as U, the generated
case as PROP; no storage, black-box or instrumentation fixture coverage is implied.

Newly both-polarity P0 criteria (14; cumulative 29): OTLP-014, OTLP-015,
OTLP-016, OTLP-017, OTLP-018, OTLP-019, OTLP-021, OTLP-026, OTLP-027,
OTLP-028, OTLP-031, OTLP-032, OTLP-033, OTLP-038.

The requested 25-criterion checkpoint is the first ten closures of this batch
in review order: OTLP-026, OTLP-028, OTLP-027, OTLP-038, OTLP-031, OTLP-032,
OTLP-033, OTLP-021, OTLP-018, OTLP-019. The four remaining closures are then
OTLP-015, OTLP-016, OTLP-014 and OTLP-017. Tables describe assertion presence.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| **25 closed** | P0 | 128 | 51 | 137 | 92 |
| **25 closed** | P1 | 100 | 22 | 61 | 106 |
| Batch 3 (+29 cumulative) | P0 | 127 | 48 | 141 | 92 |
| Batch 3 | P1 | 100 | 22 | 61 | 106 |

`cargo test -p orrery-ingest --test acceptance_otlp_decode`: 9 passed.
`cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, and `just registry`: passed.
No product finding in this batch.

## Batch 4: CLI-provisioned deployment and public capabilities

Three new live cases and extended checks in all four role cases verify a
CLI-created workspace/key on an API-key deployment bound to all interfaces on a
free port of the stack's lane, including a real Python SDK write/read, refusal of missing and
malformed credentials, and a foreign project 404. Provider credential owner
CRUD/test controls are paired with every foreign-route refusal and unchanged
owner readback. Public info stays byte-for-value equivalent with invalid API,
worker and Bearer credentials in every role; the exact documented capability
payload is also checked in API-key mode. No provider call was added.

Newly both-polarity P0 criteria (5; cumulative 34): TEN-020, BYK-019,
ING-001, ING-002, ING-004. The CLI scenario is recorded at CLI; the other
live listener assertions are BB. Both standalone child ports are terminated
and reaped in a finally block. Test-authoring errors in the SDK argument order
and URL slash were corrected before the passing run; neither is a product bug.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 4 (+34 cumulative) | P0 | 124 | 47 | 146 | 91 |
| Batch 4 | P1 | 100 | 22 | 61 | 106 |

`scripts/e2e.sh e2e/tests/test_acceptance_auth_cli.py e2e/tests/test_acceptance_roles.py`:
7 passed, followed by all 12 existing JS SDK tests passing.
`uv run --directory python --locked ruff check`,
`uv run --directory python --locked ruff format --check`,
`uv run --directory python --locked mypy`: passed.
`uv run --directory python --locked pytest`: 390 passed, 1 existing Linux-only
skip, 85 e2e deselected, 3 F-008 expected failures. `just registry`: passed.

## Batch 5: worker success and isolation controls

Seven Python cases verify the concurrency limit with three jobs and two slots,
heartbeat activity before release, exactly one successful report per job, valid
proxy usage variants, log-extra omission in both formats, and successful sandbox
jobs before and after a failing job. The sandbox's temporary directories are
removed and parent inputs remain unchanged. The existing F-008 strict failures
are preserved and do not receive passing evidence.

Newly both-polarity P0 criteria (4; cumulative 38): WRK-017, WRK-018,
WRK-019, WRK-024. These are PU cases; no Linux-only memory/fork containment
or full worker black-box result is inferred. WRK-018 still has finding F-008.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 5 (+38 cumulative) | P0 | 123 | 44 | 150 | 91 |
| Batch 5 | P1 | 100 | 22 | 61 | 106 |

`uv run --directory python --locked pytest worker/tests/test_acceptance_runtime.py`:
7 passed. `uv run --directory python --locked pytest worker tools/tests/test_registry.py`:
150 passed, 1 existing skip, 3 F-008 expected failures. Ruff check/format,
mypy and `just registry` passed. No new product finding in this batch.

## Batch 6: configured ingest admission boundaries

Eleven live cases run a separate server on free lane ports with a one-MiB raw and
decoded cap and two-operation cap. Single/batch/OTLP HTTP requests at exactly
the byte cap succeed with immediate stored-run readback; one more byte fails
with the correct surface error and no run, including chunked transfer. Gzip
expansion has the same boundary. The gRPC test counts its five-byte frame header
and verifies RESOURCE_EXHAUSTED plus absent-run readback one byte beyond it.
Sixteen multipart parts are accepted; seventeen refuse the main operation too.

Two integration cases additionally check two/three real operations in JSON and
multipart, tiny protobuf spans counted before ID validation, and exact remaining
decode-budget room versus one additional JSON value. The latter accounts for
the documented implementation's one-MiB reservation step; an initial test setup
that assumed byte-granular reservations was corrected, not reported as a bug.
The refusal has no archive; the admitted invalid operation has its raw body in
one acknowledged archive record. No missing U or alternate compression layer is
inferred from these I/BB cases.

Newly both-polarity P0 criteria (5; cumulative 43): LIM-002, LIM-003,
LIM-004, LIM-005, LIM-006.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 6 (+43 cumulative) | P0 | 123 | 44 | 155 | 86 |
| Batch 6 | P1 | 100 | 22 | 61 | 106 |

- `scripts/e2e.sh e2e/tests/test_acceptance_ingest_limits.py`: 11 passed,
  followed by 12 JS SDK tests passing.
- `cargo test -p orrery-ingest --test acceptance_admission -- --ignored`:
  2 passed against real stores.
- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`,
  `cargo test --workspace --locked`: passed.
- Ruff check/format, mypy and `just registry`: passed.
- `uv run --directory python --locked pytest`: 397 passed, 1 existing
  Linux-only skip, 96 e2e deselected, 3 F-008 expected failures.
- **Full existing Python e2e suite:** `scripts/e2e.sh` passed 95 Python
  cases with one opt-in benchmark skip, followed by all 12 JS SDK tests.
  This includes existing tiny real OpenRouter calls. Both script-owned
  processes and all per-test children were stopped by their cleanup handlers.

No new product finding in this batch.

## Batch 7: merge-state refusal controls

Three ClickHouse cases use literal expected values, independently of the core
reference merger. They check stale high-sequence events, field-level selection,
null versus empty values, late start after visible end, backward end corrections,
parent retention, error precedence, phase/sequence/event-ID ordering and an old
blob pointer failing to replace a newer inline payload. Each write is followed
by stored-state assertions; the tests do not exercise decision-affected time
selection or retention semantics.

Newly both-polarity P0 criteria (9; cumulative 52): MRG-005, MRG-006,
MRG-007, MRG-009, MRG-011, MRG-015, MRG-016, MRG-020, MRG-022.
The 50-criterion checkpoint follows the first two cases (MRG-005/006/007/015,
then MRG-016/020/022); the last case adds MRG-009/011.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| **50 closed** | P0 | 116 | 44 | 162 | 86 |
| **50 closed** | P1 | 100 | 22 | 61 | 106 |
| Batch 7 (+52 cumulative) | P0 | 114 | 44 | 164 | 86 |
| Batch 7 | P1 | 100 | 22 | 61 | 106 |

`cargo test -p orrery-storage --test acceptance_merge -- --ignored`: 3 passed.
Rust formatting, workspace clippy/unit/doc tests and `just registry` passed.
No new product finding in this batch.

## Batch 8: cost provenance and price selection

Two unit cases and two real-store ingest cases establish that any reported cost,
including zero, blocks filling the other cost parts; unmatched models retain
null costs and their token counts. A patch missing its own type, model or usage
cannot borrow those fields from the stored start for pricing. A complete event
is priced to the independently calculated $0.005. Selection checks each
tie-breaker separately in forward and reverse row order, including a global
row with maximal priority losing to a workspace row.

Newly both-polarity P0 criteria (4; cumulative 56): CST-004, CST-005,
CST-007, CST-009.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 8 (+56 cumulative) | P0 | 110 | 44 | 168 | 86 |
| Batch 8 | P1 | 100 | 22 | 61 | 106 |

Validation: `cargo test -p orrery-core --test acceptance_pricing` (2 passed);
`cargo test -p orrery-ingest --test acceptance_pricing -- --ignored`
(2 passed, isolated environment sourced); `cargo fmt --all --check`,
`cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, and `just registry` passed.
The full `just check` immediately preceding this batch passed.
No product finding in this batch.

## Batch 9: query exclusion and rollup controls

Three ClickHouse integration cases compare literal result sets for every name
comparison against null, metadata key/value matching, and root-only queries.
A 2,048-character multibyte preview excludes the remaining suffix while detail
retains it. Root token/cost thresholds and ordering use child rollups, not the
chain's repeated 999 units. The parent retains its own token/cost detail JSON
and absent first-token time even when its child supplies both.

Newly both-polarity P0 criteria (6; cumulative 62): QRY-002, QRY-004,
QRY-008, QRY-012, CST-020, CST-021. These are storage integration clauses;
API schema and black-box differential coverage is not implied.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 9 (+62 cumulative) | P0 | 104 | 44 | 174 | 86 |
| Batch 9 | P1 | 100 | 22 | 61 | 106 |

`cargo test -p orrery-storage --test acceptance_query -- --ignored`
passed 3 cases with the isolated environment sourced.
`cargo fmt --all --check`,
`cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, and `just registry` passed.
No product finding in this batch.

## Batch 10: queue locks, tenant scheduling and shutdown

Three real-Postgres cases hold both a job row and its fairness-group row locked
while eight workers lease the sixteen unlocked jobs in two waves. Every
attempt is unique, no lease is empty while unlocked eligible work remains,
and the locked job keeps null ownership/key fields and attempt zero. Group
updates are skipped until unlock. A replenished interactive backlog cannot
starve another tenant's four backfills or overwrite its same-key payloads.
Closing the queue interrupts eight pending long polls and preserves unrelated
queued work.

Newly both-polarity P0 criteria (7; cumulative 69): QUE-002, QUE-003,
QUE-004, QUE-005, QUE-006, QUE-011, QUE-018. These are bounded integration
controls; the 128-worker load and randomized-property clauses remain separate.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 10 (+69 cumulative) | P0 | 97 | 44 | 181 | 86 |
| Batch 10 | P1 | 100 | 22 | 61 | 106 |

`cargo test -p orrery-queue --test acceptance_scheduling -- --ignored`
passed 3 cases with the isolated environment sourced.
`cargo fmt --all --check`,
`cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, and `just registry` passed.
No product finding in this batch.

## Batch 11: archive isolation, visibility and credential audit

Four blob cases and two real-store API cases verify node-name boundaries,
UTC key dates, valid offload reads and same-size corrupted replacement refusal,
failed-hour isolation, and immutable UUIDv7 segments. While twelve retry writes
run, every listed final segment decodes completely; all thirteen final keys
are distinct and the original compressed bytes remain unchanged. This is a
concurrent-visibility check, not a power-cut or fsync proof.

The header audit scans every decoded envelope/body for the actual API key and
fake Authorization/Cookie canaries and finds the exact accepted request bytes.
An unavailable archive refuses acknowledgment with 503. Initial test drafting
incorrectly required no ClickHouse write on that error: DM section 8.4 explicitly
permits the parallel write to finish and requires the retry to repair the
archive before acknowledgment. The corrected test checks that documented state;
it is not a product finding and does not claim error-response atomicity.

Newly both-polarity P0 criteria (7; cumulative 76): OFF-003, OFF-004,
OFF-014, OFF-017, OFF-018, OFF-020, OFF-013. The first six reach the requested
75-criterion checkpoint; OFF-013 is the final closure. The archive admission
case covers the ingest clause, not every mutation surface.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| 75 newly closed | P0 | 95 | 43 | 187 | 83 |
| 75 newly closed | P1 | 100 | 22 | 61 | 106 |
| Batch 11 (+76 cumulative) | P0 | 95 | 43 | 188 | 82 |
| Batch 11 | P1 | 100 | 22 | 61 | 106 |

`cargo test -p orrery-blob --test acceptance_archive`: 4 passed.
`cargo test -p orrery-api --test acceptance_archive -- --ignored`: 2 passed
with the isolated environment sourced.
`cargo fmt --all --check`,
`cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, and `just registry`: passed.

## Batch 12: LangSmith ordering and malformed neighbors

Five integration cases assert that reversed multipart post/patch order cannot
restore start fields or route a patch to default; dotted-order timestamps beat
a one-microsecond start discrepancy; null patches cannot clear stored fields
or reopen a coalesced completed start. Conflicting duplicate creates and invalid
neighbors cannot replace originals or hide valid runs, including a NUL-containing
payload. Invalid UTF-8 is replaced with U+FFFD while a non-JSON neighbor alone
is dropped. A duplicate single create archives both request bodies before
returning conflict, without modifying the stored run.

Newly both-polarity P0 criteria (12; cumulative 88): ING-005, ING-008,
ING-016, ING-025, ING-027, ING-029, ING-032, ING-033, ING-035, ING-036,
ING-039, ING-046.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 12 (+88 cumulative) | P0 | 86 | 40 | 200 | 82 |
| Batch 12 | P1 | 100 | 22 | 61 | 106 |

`cargo test -p orrery-ingest --test acceptance_langsmith -- --ignored`:
5 passed with the isolated environment sourced.
`cargo fmt --all --check`,
`cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, and `just registry`: passed.
No product finding in this batch.

## Batch 13: live wire controls and SDK pagination

Eleven Python e2e cases cover identity/gzip/zstd multipart over chunked HTTP,
including truncated envelopes/streams with absent-run readback; valid current
and near-future timestamps on all three LangSmith write surfaces; a real SDK
query requesting 500 runs that traverses capped pages without losing or
duplicating any of 102 records; and authenticated gzip/zstd OTLP JSON on both
HTTP routes with the correct workspace and project headers. The data is local
and synthetic; these tests make no provider calls.

Newly both-polarity P0 criteria (11; cumulative 99): ING-006, ING-011,
ING-012, ING-013, ING-023, ING-055, QRY-039, OTLP-003, OTLP-006,
OTLP-008, OTLP-010. Positive single/batch controls are mapped only to the
applicable parameter cases. SDK pagination is E2E-PY; HTTP controls are BB.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 13 (+99 cumulative) | P0 | 84 | 31 | 211 | 82 |
| Batch 13 | P1 | 100 | 22 | 61 | 106 |

Validation:
`scripts/e2e.sh -k 'acceptance_compressed_multipart or acceptance_valid_ingest_controls or acceptance_sdk_large_limit or acceptance_otlp_compressed_valid'`:
11 passed, followed by 12 JavaScript SDK passes.
`uv run --directory python ruff check`,
`uv run --directory python ruff format --check`,
`uv run --directory python mypy`: passed.
`uv run --directory python pytest`: 397 passed, 1 platform skip,
107 e2e deselected, 3 strict expected failures for F-008.
`uv run --directory python pytest --collect-only -q -o addopts='' --import-mode=importlib`:
508 discovered; `just registry`: passed.
An initial collection command omitted the repository's importlib mode and
encountered duplicate test module names; rerunning with that configured mode
passed. No product finding in this batch.

## Batch 14: tenant-scope compiler policy audit

Three compile/refusal cases invoke the installed clippy-driver with the actual
orrery-api clippy.toml and this worktree's built Rust dependencies. Each allowed
parameter-only fixture emits metadata; each unapproved scope constructor fails
with its exact disallowed-method diagnostic and no artifact; an explicit allow
annotation compiles. This tests all three configured guards, not every handler's
data flow. The audit skips explicitly if Clippy or built dependencies are absent;
all three ran here. It uses no new dependency and never invokes nested Cargo.

Newly both-polarity P0 criterion: TEN-014 (cumulative 100).

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| 100 newly closed | P0 | 84 | 31 | 212 | 81 |
| 100 newly closed | P1 | 100 | 22 | 61 | 106 |

`uv run --directory python pytest tools/tests/test_acceptance_tenant_audit.py`:
3 passed. `uv run --directory python ruff check`,
`uv run --directory python ruff format --check`,
`uv run --directory python mypy`: passed.
`uv run --directory python pytest`: 400 passed, 1 platform skip,
107 e2e deselected, 3 strict F-008 expected failures.
Collection with importlib mode: 511 cases; `just registry`: passed.
No product finding in this batch.

## Batch 15: decoding and memory boundaries

Three unit cases and one real-store multipart case cover eight waiters on an
exhausted budget, reservation recovery, the 8 MiB zstd window and its next
representable 9 MiB value, and JSON depth 1,000 versus 1,001. The zstd frame
header is inspected independently; unrestricted zstd decodes the rejected
larger-window frame, so this tests the configured window policy rather than
corrupt bytes. A 1,000-level object input reads back exactly, while the
1,001-level operation is absent and its valid neighbor survives.

Newly both-polarity P0 criteria (3; cumulative 103): LIM-007, LIM-008,
LIM-011. Budget and zstd cases are unit evidence, not HTTP/gRPC mapping or
sustained-load evidence. Nesting integration covers run inputs, not feedback
or example payloads.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 15 (+103 cumulative) | P0 | 84 | 31 | 215 | 78 |
| Batch 15 | P1 | 100 | 22 | 61 | 106 |

`cargo test -p orrery-ingest --test acceptance_decode_limits`: 3 passed.
`cargo test -p orrery-ingest --test acceptance_nesting -- --ignored`: 1 passed,
isolated environment sourced.
`cargo fmt --all --check`,
`cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, and `just registry`: passed.
The full existing integration suite,
`scripts/test-integration.sh --test-threads=2`, also passed **308 cases**;
it started before this batch's nesting case was added, which was run separately.
No product finding in these four cases.

## Batch 16: multipart envelope boundary finding

The exact 65,536-byte non-payload envelope is accepted and its inputs read back.
The 65,537-byte envelope incorrectly returns 202 and persists the run. The
negative case is a strict expected failure, with no passing registry mapping.
This adds only positive LIM-009 coverage and closes no criterion.

**Finding B2-LIM-001 — multipart envelope limit overshoot (LIM-009).**
The contract, LangSmith compatibility section 4.4, requires 422 beyond 64 KiB
of preamble, boundary and part headers. The repro constructs an exact-size
boundary/header prefix, then one small JSON operation. At 65,537 bytes the
service returns 202 with an empty JSON object and GET returns 200 with the inputs.
The parser's counter checks the size before the next chunk and tolerates
the final chunk beyond the limit; this explains the observed overshoot.
Product code is unchanged.

Reproduce the failing expectation from this worktree with its isolated
deploy/.env:

```sh
scripts/e2e.sh --runxfail -k acceptance_multipart_envelope_boundary
```

Expected result before the product fix: one pass at 65,536, one failure at
65,537 (202 != 422). The committed command without --runxfail gives one pass
and one strict expected failure; after a fix, an unexpected pass will fail
the suite until the marker is removed.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 16 (+103 cumulative) | P0 | 85 | 31 | 215 | 77 |
| Batch 16 | P1 | 100 | 22 | 61 | 106 |

`scripts/e2e.sh -k acceptance_multipart_envelope_boundary`: 1 passed,
1 strict expected failure; JavaScript suite: 12 passed.
`uv run --directory python ruff check`,
`uv run --directory python ruff format --check`,
`uv run --directory python mypy`: passed.
`uv run --directory python pytest`: 400 passed, 1 platform skip,
109 e2e deselected, 3 strict F-008 expected failures.
Importlib collection: 513 cases; `just registry`: passed.

## Batch 17: reviewed existing auth and credential assertions

A source review found seven missing polarity annotations in six existing tests.
The tests already assert the relevant refusal or recovery controls, so this
batch corrects evidence rather than adding redundant tests. In particular:
existing bootstrap keys are ignored without creating a new key; credential
table scans exclude a canary; metadata reads succeed with decryption unavailable;
shredded credentials recover only after a new secret/data key; valid worker
tokens lease before revocation; and configuration debug/summary output excludes
credential canaries. Notes identify the precise covered clauses and limits
(two scanned tables, not the complete all-table audit; configuration output,
not every log sink). No decision-affected mapping is added.

Newly both-polarity P0 criteria (7; cumulative 110): TEN-015, BYK-005,
BYK-007, BYK-016, WRK-006, KEY-010, OPS-006. These are reviewed inventory
corrections, not seven new tests.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 17 (+110 cumulative) | P0 | 81 | 28 | 222 | 77 |
| Batch 17 | P1 | 100 | 22 | 61 | 106 |

The unchanged Rust cases passed in the full 308-case integration run and
workspace unit suite recorded above.
`just registry` and
`uv run --directory python pytest tools/tests/test_registry.py` (27 passed)
validate the evidence change.
`uv run --directory python ruff check`,
`uv run --directory python ruff format --check`, and
`uv run --directory python mypy`: passed.

## Batch 18: SDK exceptions and compatibility evidence

Four new real-SDK cases check a failing synchronous parent with a successful
LLM child over multipart and batch fallback, and an async generator ending
normally or failing after two chunks. Flush preserves both traces and rolled
usage; streaming preserves the complete reduced output, error/success status
and first-token time. The installed SDK emits only one first-token event and
strips its token kwargs before upload; tests verify the event timestamp and
full output rather than assuming an event per chunk.

Reviewed existing SDK assertions also lacked CMP aliases. This batch maps
manual duplicate creates, project-less updates, a child arriving from another
process before its parent, end-before-start defaults, and NUL input beside a
malformed neighbor. Existing helper bodies and readbacks were inspected. CMP-006
and CMP-025 gain positive coverage only; no unsupported negative is invented.

Newly both-polarity P0 criteria (12; cumulative 122): CMP-001, CMP-002,
CMP-005, CMP-007, CMP-008, CMP-011, CMP-013, CMP-028, CMP-030,
ING-054, QRY-020, QRY-031.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 18 (+122 cumulative) | P0 | 80 | 28 | 234 | 66 |
| Batch 18 | P1 | 100 | 22 | 61 | 106 |

`scripts/e2e.sh -k 'acceptance_sync_trace_failure or acceptance_async_generator'`:
4 passed, followed by 12 JavaScript passes.
`uv run --directory python ruff check`,
`uv run --directory python ruff format --check`,
`uv run --directory python mypy`: passed.
`uv run --directory python pytest`: 400 passed, 1 platform skip,
113 e2e deselected, 3 strict F-008 expected failures.
Registry tests: 27 passed; importlib collection: 517 cases;
`just registry`: passed.
No product finding in this batch.

## Batch 19: real OTLP exporter workspace refusals

Three real exporter cases (HTTP protobuf, HTTP JSON and gzip gRPC) refuse a
foreign workspace without creating a run or project. The same spans then succeed
under the owner workspace with exact usage/status; another foreign delivery
leaves the entire stored run unchanged. Existing cross-transport retry equality
assertions also gain their missing negative evidence.

Newly both-polarity P0 criteria (6; cumulative 128): CMP-060, CMP-061,
CMP-062, OTLP-001, OTLP-022, OTLP-048. The first three establish the requested
125-closure checkpoint; the order is evidence review order, not execution order.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| +125 cumulative | P0 | 80 | 28 | 237 | 63 |
| +125 cumulative | P1 | 100 | 22 | 61 | 106 |
| Batch 19 (+128 cumulative) | P0 | 77 | 28 | 240 | 63 |
| Batch 19 | P1 | 100 | 22 | 61 | 106 |

`scripts/e2e.sh -k acceptance_otlp_exporters_refuse`: 3 passed, followed by
12 JavaScript passes. The first attempt stopped before tests because a local
Postgres connection returned macOS error 49; the identical retry passed.
`uv run --directory python ruff check`,
`uv run --directory python ruff format --check`,
`uv run --directory python mypy`: passed.
`uv run --directory python pytest`: 400 passed, 1 platform skip,
116 e2e deselected, 3 strict F-008 expected failures.
Importlib collection: 520 cases; `just registry`: passed.
No product finding in this batch.

## Batch 20: SDK parent fallback and explicit identity refusal

Two real-SDK cases verify an unknown parent does not create a phantom run or
borrow another trace, and a contradictory explicit root identity is refused
without changing the existing root. Later parent creation and a child completion
keep the child's original trace. Native orphan dotted_order is null; the
LangSmith read surface synthesizes a placeholder-parent path. An initial test
assumed a single-segment SDK path; that unsupported assumption was corrected.

Newly both-polarity P0 criteria (3; cumulative 131): CMP-006, ING-021,
ING-020. No product finding.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 20 (+131 cumulative) | P0 | 74 | 28 | 243 | 63 |
| Batch 20 | P1 | 100 | 22 | 61 | 106 |

`scripts/e2e.sh -k 'acceptance_unknown_parent or acceptance_conflicting_root'`:
2 passed, followed by 12 JavaScript passes.
Python ruff check, ruff format --check and mypy: passed.
`uv run --directory python pytest`: 400 passed, 1 platform skip,
118 e2e deselected, 3 strict F-008 expected failures.
Importlib collection: 522 cases; `just registry`: passed.

## Batch 21: executable compiler and contract policy audits

Seven compiler fixtures exercise each documented production panic prohibition
using the workspace's actual lint levels, inherited by every crate, with
`-Dwarnings` and the repository Clippy configuration. Each safe alternative
produces a metadata artifact; each forbidden construct emits its specific lint
and no artifact. A contract CLI audit accepts the real OpenAPI document and
rejects a copy missing an operationId, checking the diagnostic and original
file preservation.

Newly both-polarity P0 criteria (2; cumulative 133): CFG-016, API-018.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 21 (+133 cumulative) | P0 | 74 | 28 | 245 | 61 |
| Batch 21 | P1 | 100 | 22 | 61 | 106 |

`uv run --directory python pytest tools/tests/test_acceptance_compiler_policy.py tools/tests/test_acceptance_contract_audit.py`:
8 passed. Python ruff check, ruff format --check and mypy: passed.
`uv run --directory python pytest`: 408 passed, 1 platform skip,
118 e2e deselected, 3 strict F-008 expected failures.
Importlib collection: 530 cases; `just registry`: passed.
No product finding.

## Batch 22: cursor transaction rollback and scheduler refusal evidence

A new real-Postgres test rolls back fresh, settle and backfill cursor advances,
reads every cursor/counter unchanged, then commits the same advances and reads
exact positions and totals. It exercises cursor atomicity; enqueue/cursor
atomicity remains covered by the existing scheduler integration cases.

Reviewed existing refusal assertions cover disabled rules leaving cursors alone,
leadership exclusion and backend termination, excluding the oldest of 1001
experiments from online scans while retaining its backfill reference, and rule
deletion leaving other rules' queued jobs unchanged. These four are evidence
corrections; the cursor rollback case is new.

Newly both-polarity P0 criteria (6; cumulative 139): EVL-018, EVL-023,
EVL-020, EVL-021, EVL-022, EVL-024.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 22 (+139 cumulative) | P0 | 68 | 28 | 251 | 61 |
| Batch 22 | P1 | 100 | 22 | 61 | 106 |

`scripts/test-integration.sh acceptance_rolled_back_cursor_progress --test-threads=2`:
1 passed. Reviewed unchanged integration cases passed in the full 308-case run.
`cargo fmt --all --check`,
`cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`: passed.
`just registry`: passed; registry tests: 27 passed.
No product finding.

## Batch 23: JavaScript exception flush and anonymous-marker boundary

Two new real-JavaScript-SDK cases preserve failed-parent/successful-child traces
through streamed gzip multipart and explicit flush, and refuse anonymous SDK
creation in required-key mode with an authenticated absent-run readback. The
local-mode case observes the literal `x-api-key: undefined` marker without
recording credentials. Existing surrogate repair/streaming and 105/150-limit
pagination assertions gain their missing CMP aliases.

Newly both-polarity P0 criteria (5; cumulative 144): CMP-040, CMP-041,
CMP-042, CMP-049, CMP-050.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 23 (+144 cumulative) | P0 | 68 | 28 | 256 | 56 |
| Batch 23 | P1 | 100 | 22 | 61 | 106 |

`scripts/e2e.sh -k acceptance_unknown_parent`: 1 Python pass followed by all
14 JavaScript passes. Node runner discovery: 14 cases.
`pnpm --dir ui exec prettier --check ../js/e2e/tests/acceptance_tracing.test.mjs`:
passed. `just registry`: passed; registry tests: 27 passed.
No product finding.

## Batch 24: database-enforced default project and project evidence

A new Postgres integration case bypasses application workspace creation and
checks the trigger creates exactly one tracing default. Rolling back removes
both rows; committing retains both. A duplicate default request is refused and
the original project remains byte-for-byte equal. Reviewed existing assertions
also cover same-ID/name acceptance in distinct workspaces, no duplicate or
resurrected project IDs under get-or-create, and no cache notice for changes
that cannot invalidate a name cache.

Newly both-polarity P0 criteria (4; cumulative 148): PRJ-001, PRJ-002,
PRJ-008, PRJ-011.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 24 (+148 cumulative) | P0 | 65 | 27 | 260 | 56 |
| Batch 24 | P1 | 100 | 22 | 61 | 106 |

`scripts/test-integration.sh acceptance_workspace_default_trigger --test-threads=2`:
1 passed. Reviewed existing project cases passed in the full integration run.
Cargo fmt --all --check, workspace clippy --all-targets --locked with
-D warnings, and cargo test --workspace --locked: passed.
`just registry`: passed; registry tests: 27 passed.
No product finding.

## Batch 25: malformed native resource identifiers

Three new black-box cases exercise text, a UUID with one invalid hex digit and
numeric path IDs across GET/PATCH/DELETE. Each receives a shaped 404 and leaves
the existing dataset identical. The existing exact-1-MiB/one-byte-over JSON
admission case also supplies API-006's missing valid boundary control.

Newly both-polarity P0 criteria (2; cumulative 150): API-008, API-006.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| +150 cumulative / Batch 25 | P0 | 65 | 26 | 262 | 55 |
| +150 cumulative / Batch 25 | P1 | 100 | 22 | 61 | 106 |

`scripts/e2e.sh -k 'acceptance_malformed_path_ids or acceptance_native_json_byte_boundary'`:
4 passed, followed by 14 JavaScript passes.
Python ruff check, ruff format --check and mypy: passed.
`uv run --directory python pytest`: 408 passed, 1 platform skip,
121 e2e deselected, 3 strict F-008 expected failures.
Importlib collection: 533 cases; `just registry`: passed.
No product finding in this batch.

## Batch 26: required-name merge-patch finding

**B2-API-001 / API-010:** native project and dataset PATCH accepts
`{"name":null,"description":"must-not-apply"}` with 200 and persists the
sibling description. API-010 requires null on a non-nullable field to return
400; the name schemas are non-nullable strings. Both refusal cases are strict
xfails. Valid nullable-description controls pass and preserve omitted names.
These Python BB repros supplement, not replace, required unit/integration
coverage. No product code changed; no passing negative mapping is claimed.

Repro: `scripts/e2e.sh --runxfail -k acceptance_merge_patch_nullability_boundary`.
The initial unmarked run produced 2 passed, 2 failed; each failure reports
status 200 and stored_description `must-not-apply`. The recorded strict-xfail
run (`scripts/e2e.sh -k acceptance_merge_patch_nullability_boundary`) produced
2 passed, 2 xfailed, followed by 14 JavaScript passes.

No closure; cumulative 150. Coverage remains P0 65 positive-only,
26 negative-only, 262 both, 55 none; P1 100/22/61/106.
Python ruff check, ruff format --check and mypy: passed.
`uv run --directory python pytest`: 408 passed, 1 platform skip,
125 e2e deselected, 3 strict F-008 expected failures.
Importlib collection: 537 cases; `just registry`: passed.

## Batch 27: independent event-ID derivation vectors

One unit case compares literal UUIDv5 vectors computed separately with Python
hashlib SHA-1 for operation indices 0, 1, 256 and u32::MAX. Wrong request IDs,
little-endian indices and another namespace cannot produce the accepted result;
the endpoint indices are distinct. No dependency was added.

Newly both-polarity P0 criterion (1; cumulative 151): MRG-029.
P0: 64 positive-only, 26 negative-only, 263 both, 55 none.
P1 remains 100/22/61/106.
Cargo fmt --all --check, workspace clippy --all-targets --locked with
-D warnings, and cargo test --workspace --locked: passed.
`just registry`: passed; registry tests: 27 passed.
No product finding.

## Batch 28: bounded native query controls

A new integration case writes a real run/thread, then checks bounded run,
thread and stats queries return exact IDs/counts. Missing, null and one-sided
body ranges, and missing/one-sided stats query parameters, receive shaped
400 invalid_request errors. Repeating the valid reads proves unchanged results
and run payloads. This supplies integration evidence; no new unit-layer claim.

Newly both-polarity P0 criterion (1; cumulative 152): API-015.
P0: 64 positive-only, 26 negative-only, 264 both, 54 none.
P1 remains 100/22/61/106.
`scripts/test-integration.sh acceptance_unbounded_run_thread_and_stats_queries --test-threads=2`:
1 passed. Cargo fmt --all --check, workspace clippy --all-targets --locked
with -D warnings, and cargo test --workspace --locked: passed.
`just registry`: passed; registry tests: 27 passed.
No product finding.

## Batch 29: real process role surfaces and supervisor evidence

The four existing real-binary role cases now check readiness, OpenMetrics,
native projects, LangSmith sessions, OTLP HTTP and batch writes. Accepted writes
read back through the shared all-role API; refused off-role writes leave no run.
All error shapes are checked. Initial fixture assumptions were corrected:
project lists paginate (the default lookup now filters by name), and an empty
batch is documented as invalid (the control now ingests an actual run).

Reviewed existing supervisor assertions supply valid all-role worker-command
resolution and both predicate-level and actual-child environment exclusion
controls. They do not establish the entire process background-loop matrix.

Newly both-polarity P0 criteria (3; cumulative 155, corrected after the D7
exclusion review): CFG-003, WRK-011, WRK-014. CFG-002 and FAM-005 mappings
were withdrawn: D7 references the role matrix by AC section 28.5. Tests remain
for stable representative surfaces, without claiming decision-affected criteria.

| Checkpoint | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| Batch 29 (+155 cumulative; corrected) | P0 | 63 | 24 | 267 | 54 |
| Batch 29 | P1 | 100 | 22 | 61 | 106 |

`scripts/e2e.sh -k acceptance_info_is_served_by_every_role`: 4 passed,
followed by 14 JavaScript passes. Reviewed Rust supervisor cases passed in the
workspace unit suite. Python ruff check, ruff format --check and mypy: passed.
`uv run --directory python pytest`: 408 passed, 1 platform skip,
125 e2e deselected, 3 strict F-008 expected failures.
`just registry`: passed. No product finding.

## Batch 30: readiness deadline against an accepted blackhole

A new fault test first checks the exact healthy response against real stores,
then connects ClickHouse readiness to a local TCP listener that accepts and
holds sockets without answering. A connection counter proves the failure is
not connection refusal. Readiness returns 503 in 1.8–3.5 seconds, identifies
only the trace store as unavailable and leaves liveness operational.

Design choice: a bounded local TCP blackhole implements the requested network
fault directly, without adding a toxiproxy dependency. Postgres and blob checks
still execute against real storage. The listener/task and store writer are
stopped at test completion.

Newly both-polarity P0 criterion (1; cumulative 156, corrected): OPS-003.
P0: 63 positive-only, 24 negative-only, 268 both, 53 none.
P1 remains 100/22/61/106.
`scripts/test-integration.sh acceptance_readiness_deadline --test-threads=2`:
1 passed. Cargo fmt --all --check, workspace clippy --all-targets --locked
with -D warnings, and cargo test --workspace --locked: passed.
`just registry`: passed; registry tests: 27 passed.
No product finding.

## Batch 31: HTTP metric cardinality and root-fallback finding

A new black-box test sends 10000 distinct native unknown/malformed-run paths,
custom methods, request IDs and header values. After warming both route
classes, the exact HTTP metric series set is unchanged, counts increase, and
none of the varying inputs appears in the metric text. This verifies HTTP
labels; job-kind cardinality is not claimed.

**B2-OPS-001 / OPS-004:** `CUSTOM /acceptance-not-a-route` with
`x-request-id: fallback-control` returns an empty 404 without that response
header. The `/api/v1/not-an-endpoint` control returns shaped 404 and preserves
its request ID. The unknown-root-path case is a strict xfail; no product change
or passing mapping is made for it.
Repro: `scripts/e2e.sh --runxfail -k acceptance_root_fallback_keeps_request_id`.
The unmarked joint run produced 1 pass and this failure (header None instead of
fallback-control). This finding does not change OPS-004's preexisting
both-polarity assertion presence; it remains a confirmed missing behavior.

Newly both-polarity P0 criterion (1; cumulative 157, corrected): OPS-009.
P0: 62 positive-only, 24 negative-only, 269 both, 53 none.
P1 remains 100/22/61/106.
`scripts/e2e.sh -k 'acceptance_ten_thousand_paths or acceptance_root_fallback'`:
1 passed, 1 xfailed, followed by 14 JavaScript passes.
Python ruff check, ruff format --check and mypy: passed.
`uv run --directory python pytest`: 408 passed, 1 platform skip,
127 e2e deselected, 3 strict F-008 expected failures.
Importlib collection: 539 cases; `just registry`: passed.

## Batch 32: real provider refusal through the supervised worker

A new end-to-end test submits one tiny credential-check prompt with a deliberately
nonexistent OpenRouter model. The supervised worker calls the real proxy/provider
and records a terminal failed job in one attempt, no success result and sanitized
proxy/provider status. Job list and detail agree. The credential is deleted.

Design choice: this refusal boundary intentionally overrides the normal fixture
model with a nonexistent model; max_tokens is 1 and the prompt is `OK`.
The existing valid-model test remains the success control. No provider secret
is assigned to a local variable or included in assertions.

Newly both-polarity P0 criteria (2; cumulative 159, corrected): LLM-019, WRK-021.
P0: 60 positive-only, 24 negative-only, 271 both, 53 none.
P1 remains 100/22/61/106.
`scripts/e2e.sh -k acceptance_provider_refusal_cannot`: 1 passed, followed
by 14 JavaScript passes. Python ruff check, ruff format --check and mypy: passed.
`uv run --directory python pytest`: 408 passed, 1 platform skip,
128 e2e deselected, 3 strict F-008 expected failures.
Importlib collection: 540 cases; `just registry`: passed.
No product finding.

## Full-suite correction: isolate the metric registry

The first full Python e2e run found a test-isolation error: the supervised
worker's first lease request legitimately introduced the bounded
`/api/v1/worker/jobs/lease` HTTP series during the cardinality snapshot. It
finished with 122 passed, 1 failed, 1 benchmark skip and 4 expected failures.
This was not a product cardinality finding.

The cardinality case now starts its own process on free lane ports,
with `--worker-command ''`, while using the same isolated real stores. The
process is terminated and reaped in fixture cleanup. Its metric registry cannot
be changed by the main test server's worker requests. Coverage is unchanged.

`just check`: passed before and after this adjustment; the second full log is
`target/acceptance/continuation-full-check-isolated.log`.
`scripts/e2e.sh`: the full existing Python e2e suite plus all current additions
passed after the adjustment: 123 passed, 1 opt-in benchmark skip, 4 strict
expected failures (B2-LIM-001, two B2-API-001 cases, B2-OPS-001), followed by
all 14 JavaScript passes. Log:
`target/acceptance/continuation-full-e2e-isolated.log`.

## Decision-exclusion correction

D7 in `docs/testing/spec-gap-proposals.md` names AC section 28.5 (F-ROLE),
not just individual IDs. Treat CFG-002 and FAM-005 as decision-affected and
withdraw this continuation's new mappings for them. Their stable representative
route tests remain useful, but do not count toward those criteria. F-GRANT and
F-DEL exclusions also explicitly expand to FAM-004 and FAM-006 in the remaining
list; these were already excluded as families in the original report.

The earlier batch 29–32 tables and closure counts above are corrected to this
policy. The requested +25/+50/+75/+100/+125/+150 checkpoints are unaffected.
Current continuation closures: **159 P0**, no P1 closures yet.
Current P0 presence: 60 positive-only, 24 negative-only, 271 both, 53 none.
P1 remains 100/22/61/106. This is a conservative interpretation of D7's family
reference, not a new product decision.

`just registry` and `uv run --directory python pytest tools/tests/test_registry.py`:
passed (27 registry tests). The unchanged tests passed the full checks and e2e
suite recorded immediately above.

## Batch 33: real SDK error trace preservation

Three new SDK cases cover a refused real OpenRouter call through wrap_openai,
a failing parent with a successful child in LangSmith OTel mode, and a refused
real OpenRouter call through OpenAI-v2 GenAI instrumentation. They verify error
completion, identity/parentage, model where applicable, no invented usage and
SDK/native readback. Child processes isolate process-wide OTel instrumentation.
Provider boundaries use the same deliberately nonexistent model and one-token
`OK` prompt as batch 32. Existing successful plain/streamed provider cases gain
missing CMP aliases after assertion review.

Newly both-polarity P0 criteria (5; cumulative 164): CMP-004, CMP-025,
CMP-063, OTLP-044, OTLP-046.
P0: 57 positive-only, 24 negative-only, 276 both, 51 none.
P1 remains 100/22/61/106.
`scripts/e2e.sh -k 'acceptance_wrapped_provider_refusal or acceptance_langsmith_otel_mode_preserves or acceptance_instrumented_provider_refusal'`:
3 passed, followed by 14 JavaScript passes. Existing success controls passed
the full e2e suite recorded above.
Python ruff check, ruff format --check and mypy: passed.
`uv run --directory python pytest`: 408 passed, 1 platform skip,
131 e2e deselected, 3 strict F-008 expected failures.
Importlib collection: 543 cases; `just registry`: passed.
No product finding.

## Batch 34: LangSmith event classification

A new unit test drives real decode, normalization and placement for all four
create/patch × end-time-present/absent combinations. It verifies exact event
kind, identity, fields and sequence. Unknown wire heartbeat hints cannot create
reserved heartbeat events, and an ended create remains a start event.
The helper is a test-only child module so private production placement is
exercised directly without changing its visibility or adding database fixtures.

Newly both-polarity P0 criterion (1; cumulative 165): MRG-001.
P0: 57 positive-only, 24 negative-only, 277 both, 50 none.
P1 remains 100/22/61/106.
`cargo test -p orrery-ingest --lib acceptance_langsmith_event_kinds`: 1 passed.
`cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, `just registry`, and
`uv run --directory python pytest tools/tests/test_registry.py`: passed.
No product finding.

## Batch 35: evaluator definition limits

Four unit tests and 26 HTTP boundary cases cover evaluator names/descriptions,
code source/time/memory/feedback keys, judge message count/total template bytes,
model/temperature/completion tokens, and output property count/name/enum count.
Accepted values round-trip exactly; every adjacent invalid replacement returns
400 and leaves the complete prior revision unchanged. Judge credentials are
fake test credentials and no provider request is made.

Decision: the source length lower bound also requires a valid top-level
`evaluate` declaration. The positive control uses that minimal declaration;
an empty source is refused. A one-byte source cannot satisfy both constraints.
Rust schema fixtures explicitly order their Value map keys lexically; schema
property-order behavior is not claimed by this boundary batch.

Newly both-polarity P0 criterion (1; cumulative 166): LIM-042.
P0: 57 positive-only, 24 negative-only, 278 both, 49 none.
P1 remains 100/22/61/106.
`cargo test -p orrery-core --test acceptance_evaluator_limits`: 4 passed.
`scripts/e2e.sh -k acceptance_evaluator_boundary`: 26 passed, then 14 JavaScript passes.
`cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, Python ruff check, ruff format --check, mypy,
and `just registry`: passed.
`uv run --directory python pytest`: 408 passed, 1 platform skip,
157 e2e deselected, 3 strict F-008 expected failures. Importlib collection: 569.
An intermediate unit fixture expected insertion order from a sorted JSON Value
map and an over-specific error prefix; both test expectations were corrected.
A concurrent registry check saw the unit file while being edited; rerunning
after registration passed. No product finding.

## Batch 36: wrong-secret authentication indistinguishability

A new black-box test creates live, expiring and revoked keys. Live and pre-expiry
keys read the exact owner project page. Unknown prefixes and wrong secrets for
live/revoked/expired records all return the same unauthorized code/message;
correct revoked/expired credentials also receive 401. The live key continues
to work afterward. Every transient key is revoked during cleanup; plaintext
keys never escape the hidden creation helper except as redacted SecretText.

Clarification: the first draft incorrectly required identical messages even
when the caller held the actual revoked secret. The contract requires comparing
the secret before revealing its state, not hiding state from its holder. The
corrected test checks that boundary. This is not a product finding or a timing
proof; existing core/meta tests cover the comparison and ordering primitives.

Newly both-polarity P0 criterion (1; cumulative 167): TEN-019.
P0: 57 positive-only, 23 negative-only, 279 both, 49 none.
P1 remains 100/22/61/106.
`scripts/e2e.sh -k acceptance_key_rejection`: 1 passed, then 14 JavaScript passes.
Python ruff check, ruff format --check, mypy, and `just registry`: passed.
`uv run --directory python pytest`: 408 passed, 1 platform skip,
158 e2e deselected, 3 strict F-008 expected failures. Importlib collection: 570.

## Batch 37: checked DNS addresses are used once

A controlled resolver returns the local test provider on its first call and
an unbound address on any subsequent call. The real LLM HTTP client receives
the expected provider JSON with exactly one resolver invocation and one request.
A separate client with no allowlist refuses a mixed public/private DNS answer
and leaves the provider request counter unchanged. The server task is aborted
and joined; it binds a free port. No external provider or new dependency is used.

Newly both-polarity P0 criterion (1; cumulative 168): LLM-010.
P0: 57 positive-only, 22 negative-only, 280 both, 49 none.
P1 remains 100/22/61/106.
`cargo test -p orrery-llm --test acceptance_dns`: 1 passed.
`cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, `just registry`, and
`uv run --directory python pytest tools/tests/test_registry.py`: passed (27 registry tests).
No product finding.

## Batch 38: dependency refusal and public info

Two new real-store fault tests verify healthy project readback, then close the
metadata pool and evict the key cache. Native, LangSmith and OTLP HTTP all return
503 with Retry-After and exact sanitized bodies; database names, URLs, host,
SQL and pool error text are absent. A separate test confirms all three readiness
checks are unavailable (closed metadata pool, reserved non-listening ClickHouse
endpoint, a private blob root replaced with a file), yet `/langsmith/info`
returns its identical capability body before and after ingest shutdown.

The unavailable clients model dependency loss without stopping shared test
containers. This batch does not claim the gRPC auth path, memory-budget
exhaustion, or a concurrent shutdown storm. All fault resources are private,
ports stay in range, the filesystem fault is removed, and stores are closed.

Newly both-polarity P0 criteria (4; cumulative 172): TEN-010, API-004,
API-012, ING-003. Positive controls are the valid healthy reads/capability body;
negative controls are the shaped dependency refusals and unchanged public info.
P0: 57 positive-only, 19 negative-only, 284 both, 48 none.
P1 remains 100/22/61/106.
`scripts/test-integration.sh acceptance_ --test-threads=4`: 47 passed, including
both new cases. `cargo fmt --all --check`,
`cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, `just registry`, and
`uv run --directory python pytest tools/tests/test_registry.py`: passed (27 registry tests).
No product finding.

## Batch 39: payload representation and reviewed storage controls

A new real-store API test replaces a small inline output with a large offloaded
output, then an empty inline object. The offloaded detail has exact byte size
and no inline value/pointer. Returning inline removes size/preview/pointer
fields; full-payload reads return the new value at each stage, with unchanged
identity and inputs.

Assertion review adds two missing mappings to existing tests: the thread fixture
repeats every child's token total on its chain, but the asserted total stays 30
instead of 60; the filesystem payload test reads exact bounded bytes before and
after corrupting/restoring the compressed object and checks size/hash independently.
These mappings cover those clauses only, not every embedding/cost variant or
an exhaustive memory-exhaustion campaign.

Newly both-polarity P0 criteria (3; cumulative 175): OFF-007, THR-006, SEC-010.

| Continuation closures | Priority | Positive only | Negative only | Both | None |
| --- | --- | ---: | ---: | ---: | ---: |
| 175 | P0 | 55 | 18 | 287 | 48 |
| 175 | P1 | 100 | 22 | 61 | 106 |

`scripts/test-integration.sh acceptance_payload_variants`: 1 passed.
`scripts/test-integration.sh threads_group_turns_with_model_totals_and_feedback`: 1 passed.
The filesystem corruption test passed in `cargo test --workspace --locked`.
`cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, `just registry`, and
`uv run --directory python pytest tools/tests/test_registry.py`: passed (27 registry tests).
No product finding.

## Batch 40: independent archive/event identity readback

Two live HTTP cases send batch and reordered multipart requests to a private
real binary with its own blob root. A small test helper independently decodes
the documented zstd/big-endian archive framing. Direct real ClickHouse reads
then check every event ID against Python hashlib SHA-1 UUIDv5 and every sequence
against the envelope base plus wire index. Multipart begins with a patch before
its post. Both protocols preserve all four operations and final outputs.

A repeated client x-request-id is echoed for correlation, while archive IDs
remain distinct server UUIDv7s. Fake body request/event IDs and sequence values
do not affect stored identity. The helper owns/reaps its process and uses
free lane ports; no new dependencies or product changes.

Newly both-polarity P0 criteria (2; cumulative 177): ING-010, ING-053.
These are HTTP/real-store assertion mappings; the inventory records BB and
does not claim an independent replay campaign or all required-layer executions.
P0: 54 positive-only, 18 negative-only, 289 both, 47 none.
P1 remains 100/22/61/106.
`scripts/e2e.sh -k acceptance_client_request_id`: 2 passed, then 14 JavaScript passes.
Python ruff check, ruff format --check, mypy, and `just registry`: passed.
`uv run --directory python pytest`: 408 passed, 1 platform skip,
160 e2e deselected, 3 strict F-008 expected failures. Importlib collection: 572.
No product finding.

## Batch 41: multipart length hints and attachment namespace

Two black-box/blob cases use a private real server. Deliberately false zero
length hints on main/output/attachment parts cannot truncate payloads; attachment
MIME readback removes the SDK length parameter. Normal, slash, nested-slash,
Unicode and 1024-byte names download exact bytes with attachment, nosniff and
sandbox headers. Actual blob paths use numeric part indices under the run/event
namespace. Traversal and 1025-byte names are dropped without extra files.
A NUL header is a whole-request 422 with no readable run, archive or attachment.

The initial fixture mixed a NUL header with otherwise valid parts and expected
202. That was an invalid test expectation: malformed multipart headers reject
the envelope. Splitting the refusal case preserves the documented boundary;
no product finding is reported.

Newly both-polarity P0 criteria (2; cumulative 179): ING-007, SEC-008.
P0: 53 positive-only, 18 negative-only, 291 both, 46 none.
P1 remains 100/22/61/106.
`scripts/e2e.sh -k 'acceptance_multipart_names or acceptance_nul_attachment'`:
2 passed, then 14 JavaScript passes.
Python ruff check, ruff format --check, mypy, and `just registry`: passed.
`uv run --directory python pytest`: 408 passed, 1 platform skip,
162 e2e deselected, 3 strict F-008 expected failures. Importlib collection: 574.

## Batch 42: overlapping rate-bucket contention

A new real-Postgres load/fault test starts 32 concurrent lease calls over 128
jobs. Each job needs two of three one-request-per-minute buckets; adjacent
jobs supply opposing bucket orders. A transaction holds the actual bucket rows
while callers start, then releases them. All calls finish inside ten seconds,
exactly one job leases once, and the other 127 remain queued with zero attempts
and no lease. The fresh database's deadlock counter remains zero; every call
also succeeds without a database error. No rates or clock values are altered.

Newly both-polarity P0 criterion (1; cumulative 180): QUE-008.
Inventory layer LOAD records this bounded storm with real lock contention;
it is not an unbounded concurrency proof or a separate Postgres log audit.
P0: 53 positive-only, 18 negative-only, 292 both, 45 none.
P1 remains 100/22/61/106.
`scripts/test-integration.sh acceptance_overlapping_bucket_storm`: 1 passed.
`cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, `just registry`, and
`uv run --directory python pytest tools/tests/test_registry.py`: passed (27 registry tests).
No product finding.

## Batch 43: log framing with client control characters

New JSON/text process cases send newline, carriage-return, ANSI and fake-JSON
strings in run/project/dataset names, metadata keys/values and tags, plus a
fake-JSON request-ID header. Accepted values read back exactly. Evaluator names
with controls are refused without changing the evaluator list. After shutdown,
every JSON line parses with a timestamp and every text line retains its
standard timestamp/level prefix; neither stream contains raw CR/ANSI bytes or
an injected record. Created projects and datasets are deleted.

Initial fixture correction: project/dataset names permit controls except NUL,
while evaluator names reject controls. The test now checks each documented
surface behavior rather than requiring the evaluator policy everywhere.
No product finding.

Newly both-polarity P0 criterion (1; cumulative 181): OPS-019.
P0: 53 positive-only, 18 negative-only, 293 both, 44 none.
P1 remains 100/22/61/106.
`scripts/e2e.sh -k acceptance_client_control_characters`: 2 passed, then 14 JavaScript passes.
Python ruff check, ruff format --check, mypy, and `just registry`: passed.
`uv run --directory python pytest`: 408 passed, 1 platform skip,
164 e2e deselected, 3 strict F-008 expected failures. Importlib collection: 576.

## Batch 44: real replay CLI and protocol equality

A new CLI/real-store test writes batch, single create/patch, multipart
plain/gzip/zstd, and real OTel JSON/protobuf/gRPC exports. Its private archive
also records a refused duplicate create. The CLI creates a fresh target database,
reports exactly ten records, nine written and one duplicate, and produces the
same nine raw event rows (every column) and identical native run details.
Offloaded output is included. Archive SHA-256 fingerprints never change.

A second replay without permission fails and changes no rows/archive bytes.
An absent workspace selector reports all-zero counts and cannot affect the
existing workspace. `--allow-existing` then succeeds explicitly. The isolated
target database is dropped in finally cleanup; source/target servers are reaped.
This does not claim feedback-protocol equality or every pricing/replay edge;
existing integration coverage remains independently mapped.

Newly both-polarity P0 criteria (3; cumulative 184): OFF-022, OFF-023, OFF-024.
P0: 51 positive-only, 18 negative-only, 296 both, 43 none.
P1 remains 100/22/61/106.
`scripts/e2e.sh -k acceptance_replay_cli`: 1 passed, then 14 JavaScript passes.
`scripts/e2e.sh -k 'acceptance_client_request_id or acceptance_multipart_names or acceptance_nul_attachment or acceptance_client_control_characters or acceptance_replay_cli'`:
7 passed, then 14 JavaScript passes (all users of the extended private-server helper).
Python ruff check, ruff format --check, mypy, and `just registry`: passed.
`uv run --directory python pytest`: 408 passed, 1 platform skip,
165 e2e deselected, 3 strict F-008 expected failures. Importlib collection: 577.
No product finding.

## Batch 45: governance controls and deployment-guard finding

Three audit cases run the actual license CLI and policy, compare exact SDK pins
with uv.lock, exercise pnpm frozen-lockfile refusal on a private copied manifest,
and inspect real tracked paths/Git ignore behavior. An attempted copied SDK
version change cannot rewrite its lockfile or the repository manifest. No
replacement dependency is installed.

Newly both-polarity P0 criteria (3; cumulative 187): GOV-001, GOV-006, GOV-007.
P0: 51 positive-only, 18 negative-only, 299 both, 40 none.
P1 remains 100/22/61/106.

**Finding B2-GOV-001 / GOV-002:** `check_dependencies.check` accepts both a
Dockerfile `FROM litellm:latest` and Compose `image: litellm:latest`. It only
examines recognized source manifests/lockfiles, so these deployment files are
not inspected. Each isolated fixture first proves a permitted image passes,
then changes only the deployment image. The real guard still returns 0 and
reports zero violations. No forbidden package/image is installed or run.
Two strict xfails retain this documented refusal expectation without product
changes or passing registry credit.

Repro: `uv run --directory python pytest tools/tests/test_acceptance_governance.py --runxfail -k forbidden_deployment`
→ 2 failures, each at the expected guard status (observed 0, required 1).
`uv run --directory python pytest tools/tests/test_acceptance_governance.py`:
3 passed, 2 strict expected failures.
Python ruff check, ruff format --check, mypy, and `just registry`: passed.
`uv run --directory python pytest`: 411 passed, 1 platform skip,
165 e2e deselected, 5 strict expected failures (three F-008, two B2-GOV-001).
Importlib collection: 582. This audit checks tracked artifact paths and ignore
rules; existing secret-content scanning remains separate evidence.

## Batch 46: absent provider credentials

A real e2e test runs three provider-dependent tests in a child pytest process
with OPENROUTER_API_KEY removed. All three skip with the documented reason,
no test fails, and the running service remains healthy before and after.
The whole existing e2e suite also passes with that variable removed.

Newly both-polarity P0 criterion (1; cumulative 188): GOV-003.
P0: 51 positive-only, 18 negative-only, 300 both, 39 none.
P1 remains 100/22/61/106.
`scripts/e2e.sh -k acceptance_missing_provider_key`: 1 passed, JavaScript 14 passed.
`env -u OPENROUTER_API_KEY scripts/e2e.sh`: Python 148 passed, 14 skipped,
417 deselected, 4 strict expected failures; JavaScript 13 passed, 1 skipped.
Python ruff check, ruff format --check, mypy, and `just registry`: passed.
`uv run --directory python pytest`: 411 passed, 1 platform skip,
166 e2e deselected, 5 strict expected failures. Importlib collection: 583.
No new product finding.

## Batch 47: worker HTTP bounds

Two live HTTP cases cover lower/upper worker lease, heartbeat, failure-error and
retry bounds, wrong JSON type, worker-id characters, and empty/overfull kind
lists. Accepted leases return exactly no jobs for a unique nonexistent kind;
refusals return shaped invalid_request and cannot create jobs. Valid missing-job
reports reach not_found; invalid report bounds fail before lookup. Tokens are
revoked in cleanup. Result-size atomicity remains the separately tested Rust
real-store case, not a new HTTP claim in this batch.

Newly both-polarity P0 criterion (1; cumulative 189): LIM-040.
P0: 51 positive-only, 18 negative-only, 301 both, 38 none.
P1 remains 100/22/61/106.
`scripts/e2e.sh -k acceptance_worker_`: 2 passed; JavaScript 14 passed.
Python ruff check, ruff format --check, mypy and `just registry`: passed.
`uv run --directory python pytest`: 411 passed, 1 platform skip,
168 e2e deselected, 5 strict expected failures. Importlib collection: 585.
No product finding.

## Batch 48: structured proxy log content

A real local provider call through a leased job yields one JSON proxy log with
the exact job ID, status, token counts and a nonnegative decimal latency.
Persisted job usage agrees. Every captured trace-level record excludes the
prompt, completion, provider-secret canary, worker token and job key.
The provider task is aborted/joined and fixture databases dropped.

Newly both-polarity P0 criterion (1; cumulative 190): LLM-015.
P0: 51 positive-only, 17 negative-only, 302 both, 38 none.
P1 remains 100/22/61/106.
`cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`,
`cargo test --workspace --locked`, and `just registry`: passed.
`scripts/test-integration.sh acceptance_proxy_logs`: 1 passed.
An initial fixture assumed numeric JSON for u128 latency; tracing emits a
decimal string. The corrected assertion parses that string without changing
the product or inventing a numeric-wire requirement. No product finding.

## Batch 49: rule admission and a future-backfill finding

Unit tests accept the positive finite sampling-rate endpoints and reject zero,
negative, above-one and nonfinite values. Live HTTP cases persist name/rate/grace
boundaries; adjacent invalid replacements leave the complete rule unchanged.
An exact 400-day backfill persists its timestamps; one microsecond more, an
empty interval and a two-minute future end return shaped 400 without replacing
the original range or queuing jobs for the empty project. Internal scheduler
pages, caps and tick timing are outside these assertions.

Newly both-polarity P0 criterion (1; cumulative 191): LIM-043.
P0: 51 positive-only, 17 negative-only, 303 both, 37 none.
P1 remains 100/22/61/106. This is clause-level coverage; the finding below
prevents full conformance for this criterion.

**Finding B2-RULE-001 / LIM-043:** a backfill ending 30 seconds in the future
returns 202 and persists the future timestamp, despite the OpenAPI requirement
that the range may not end in the future. Readback confirms the side effect.
The production handler allows a 60-second tolerance. A strict xfail preserves
the documented refusal without product changes or passing mapping.
Repro: `scripts/e2e.sh --runxfail -k acceptance_backfill_refuses_a_near_future`.
The initial unmarked execution failed after confirming the persisted timestamp.
An earlier overlapping test-server setup failed to connect; after both prior
scripts exited, the isolated repro confirmed the product behavior.

`scripts/e2e.sh -k 'acceptance_rule_write_boundaries or acceptance_backfill_'`:
8 passed, 1 strict expected failure; JavaScript 14 passed.
Python ruff check, ruff format --check, mypy; Rust fmt check, workspace clippy
with -D warnings, workspace tests; and `just registry`: passed.
`uv run --directory python pytest`: 411 passed, 1 platform skip,
177 e2e deselected, 5 strict expected failures. Importlib collection: 594.

## Batch 50: local workspace selection

A real-store API test creates the same project name in the default workspace
and a selected workspace of the default organization, checking each persisted
workspace ID. Foreign, unknown and malformed workspace headers refuse a write
with shaped errors; default project readback is unchanged and excludes the
refused name.

Newly both-polarity P0 criterion (1; cumulative 192): API-016.
P0: 50 positive-only, 17 negative-only, 304 both, 37 none.
P1 remains 100/22/61/106.
Rust fmt check, workspace clippy with -D warnings, workspace tests and
`just registry`: passed.
`scripts/test-integration.sh acceptance_local_workspace`: 1 passed.
No product finding.

## Batch 51: omitted control assertions

No test or product code changes. Seven already-present assertions were read
against their criterion text and added to the reviewed inventory, each at the
test's actual layer and with its actual polarity:

| Test | Criterion | Polarity | Asserted clause |
| --- | --- | --- | --- |
| `acceptance_proxy_logs_counts_without_prompt_completion_or_keys` | WRK-007 | positive | A current job key works as Bearer on the proxy route |
| `api_keys_are_shown_once_listed_and_revoked_at_once` | API-014 | negative | A key listing holds no key field or generated secret |
| `every_operation_of_the_contract_is_routed_once` | API-001 | negative | A duplicate route fails the cardinality check |
| `acceptance_zstd_window_accepts_eight_mib_and_refuses_next_representable_window` | SEC-004 | positive | A frame at the 8 MiB window decodes completely |
| `acceptance_otlp_generated_valid_messages_decode_to_their_values` | SEC-003 | positive | Generated valid protobuf decodes to its own values |
| `local_mode_starts_in_the_default_workspace` | CFG-009 | positive | Startup succeeds with healthy metadata and blob stores |
| `secrets_never_appear_in_debug_output_or_the_summary` | CFG-014 | positive | A valid URL resolves; its password stays out of the summary |

These are controls for criteria that already had the other polarity. They do
not satisfy other clauses or layers: API-014 stays an audit criterion, SEC-003
needs the other fuzz targets, SEC-004 needs its black-box layer and CFG-009 its
chaos layer. The CFG-014 note says the summary contains the sanitized value,
because the test uses a substring check rather than whole-summary equality.

Newly both-polarity P0 criteria (7; cumulative 199): API-001, API-014, CFG-009,
CFG-014, SEC-003, SEC-004, WRK-007.
P0: 48 positive-only, 12 negative-only, 311 both, 37 none.
P1 remains 100/22/61/106.
`just check`: passed, and `verify-discovery` matched cargo 849, pytest 594,
node 14 and vitest 1. No product finding.
