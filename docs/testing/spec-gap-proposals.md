# Campaign B-6: proposed contract decisions

## Decisions (2026-10-29)

Under D18, the coordinator accepts all 29 entries, with D9 modified below;
the user may overrule. This section supersedes the proposal status and any
conflicting recommendation in the original review retained below.

- **Accepted as recommended:** D1–D8, D23, D24; IO G1–G8; oracle G1–G3,
  G8, O1–O7, L1 and L2; coverage gaps C1–C3. Aliases identify the same
  accepted entries, not additional decisions.
- **D9 accepted with modification:** thread-level online evaluators are an
  accepted v1 LangSmith-parity gap, scheduled after the backend campaign.
  They remain in v1 scope; the original recommendation to defer them from
  v1 is superseded.
- **Implementation order:** apply the contract, ADR and code changes after
  milestone 2b is merged, in risk order. D9 follows the backend campaign
  as scheduled above. The implementation status below records the subsequent changes.

## Implementation status

The accepted contract changes and implementation/regression commits below are
complete in risk order. `DONE` identifies product behavior or its retaining
regression, not exhaustive campaign acceptance coverage. The original review
below is historical: its “Today”, recommendations and conditional wording refer
to baseline `campaign/registry` at `4ae58d8`, not the current implementation.
The contracts, ADRs and implementation records supersede that baseline text.

| Entry | Decision | Status and implementation/regression commit |
| --- | --- | --- |
| 1 | D3 | DONE (`f3da49f`) — local authority and Origin admission |
| 2 | D5 | DONE (`ea44ab1`) — live runner credential references and scoped reads |
| 3 | D24 | DONE (`1b2cb50`, `091f099`, `42ff939`, `6f031c8`) — deletion/admission fences, credential-unusable feedback, per-row outcome regressions. Settled again in [ADR 0035](../adr/0035-late-work-around-deleted-dependencies.md): no AC 28.6 row is open, data model 12.1 has 18 rows, and the crash and race matrix runs under `just test-integration` |
| 4 | D23 | DONE (`d5946e0`) — terminal detail compaction and durable receipts |
| 5 | D1 / IO G1 / oracle G1 | DONE (`0f73114`) — lossless numeric tokens and versioned replay |
| 6 | O2 | DONE (`1a29a7d`) — merged replay invariance versus physical counts |
| 7 | O5 | DONE (`7f2bc73`) — pricing detail priority and component rounding |
| 8 | O7 | DONE (`93063d8`) — exact integral usage counts, versioned normalization |
| 9 | O4 | DONE (`2351563`) — shared identity selection and deterministic cycle repair |
| 10 | C2 | DONE (`e2493c3`) — first-write feedback identity through deletion/replay |
| 11 | D8 | DONE (`0a11faa`, `fc85a5e`, `8108d61`) — transactional copy/review and trigger provenance |
| 12 | D9 | SKIPPED — accepted v1 gap, scheduled after the backend campaign |
| 13 | C1 | DONE (`e997bee`) — separate eligibility/elapsed clocks and settle policy |
| 14 | D2 | DONE (`3cc8597`) — configuration absence versus unusable credentials |
| 15 | D4 | DONE (`e627415`) — ordered proxy validation without call reservation effects |
| 16 | D7 | DONE (`d0e016f`, `0122a56`, `0a120fa`) — role gating, exported fallback metric, listener placement |
| 17 | D6 / IO G2 / oracle G2 | DONE (`ce1c407`) — normalized-start semantics across protocols |
| 18 | O1 | DONE (`622d2a3`) — naive UTC and containing microsecond precision |
| 19 | O3 | DONE (`aa769f6`) — error JSON byte thresholds and decoded full reads |
| 20 | D6 / IO G5 | DONE (`9a03697`) — independent binary64 sampling vectors |
| 21 | D6 / IO G4 | DONE (`d46c7e9`) — bounded portable quantiles and rollout measurements |
| 22 | D6 / IO G6 / L2 buckets | DONE (`6bcbe44`) — dense buckets and signed pre-epoch alignment |
| 23 | L1 | DONE (`2f28669`) — earliest-child provisional parents and real-parent arrival |
| 24 | L2 threads | DONE (`3b2bec4`) — maximum known selected-root end |
| 25 | D6 / IO G7 | DONE (`ca031e6`) — portable tokenizer corpus with index on/off |
| 26 | O6 | DONE (`8728935`) — regex dialect and compiled-size conformance |
| 27 | D6 / IO G3 / oracle G3 | DONE (`0d4ed18`) — UTF-8 byte index limits and full-extra fidelity |
| 28 | D6 / IO G8 / oracle G8 | DONE (`44bef3d`, `b76ba8e`) — Unicode scalar previews across producers, comment preview unit |
| 29 | C3 | DONE (`f1b79ab`) — optional workspace header matrix |
| 31 | DS-12 | DONE (`16da398`, `031ec2b`) — `base` is the default split and an ordinary name; native empty-list refusal; `dataset_split` in the metadata filter |

D6 is DONE through its seven rows; it is not a separate behavior change.
The additional campaign findings are closed by:

- **F-001: DONE (`05d13db`)** — a three-second default trace-store read deadline,
  `ORRERY_TRACE_READ_TIMEOUT_MS`, and 503 with Retry-After across native and
  LangSmith read surfaces; unanswering-server regression plus a paused-container
  check.
- **F-005: DONE (`0f73114`)** — D1 exact numeric preview/full payload tokens.
- **F-006: DONE (`2351563`, `2f28669`)** — deterministic earliest-child placeholder
  selection and reverse-arrival/real-parent regression.
- **F-007: DONE (`e2493c3`)** — C2 retained first-write feedback filing.

Verification limits remain explicit: every F-DEL row has a regression of its
outcome, but both race orders are exercised only for rows 1 and 8, and the
complete race/crash matrix and long-duration retention soak are campaign work,
not established by these regressions. Terminal compaction remains operator-enabled
by the rollout setting in ADR 0023, so the 30-day horizon takes effect only after
an operator enables it; ADR 0033 turns it on by default once its measured gates
pass. Quantile cost increased; [the rollout measurements](quantile-rollout.md)
record that tradeoff and do not promise a service latency bound. The oracle was
not modified. Registry links describe reviewed assertion clauses, not passing
exhaustive campaign coverage.

## Historical proposal review

Reviewed against branch `campaign/registry` at `4ae58d8` on 2026-10-29. Campaign
amendment A.2 / D18 superseded the older “user decides” text: the coordinator
decides, records rationale, and reports it; the user may overrule.

Sources: campaign-plan §7.3; acceptance criteria (AC) §§28.4–28.6 and 31;
IO catalog §3.5; oracle `python/oracle/GAPS.md` (G1–G3, G8, O1–O7, and its
subsequent L1/L2 notes). The campaign files were read from the main checkout's
ignored `reports/test-campaign/`; the oracle notes from the oracle worktree.
They are not copied into this repository. Contract abbreviations below link to
[DM](../contracts/data-model.md), [LC](../contracts/langsmith-compat.md),
[architecture](../architecture.md), and [OpenAPI](../../api/openapi.yaml).
Code citations are repository-relative `file:function` (SQL citations name the
view or expression). Existing tests are evidence of their assertions only.
Unexecuted container, SDK and concurrency cases are not claimed as verified.

Order is descending risk: security and destructive operations, irreversible
representation/accounting choices, workflow semantics, then query presentation.
Aliases share an entry rather than proposing contradictory decisions twice.
D6 is the umbrella for the seven separately actionable IO G2–G8 entries.
All required IDs are indexed at the end.

The prior coverage audit found 113 P0 and 116 P1 criteria with no mapped test;
that is missing evidence, not 229 new contract gaps. Additional ambiguities
exposed by that audit are C1 (time guarantees), C2 (feedback filing with
conflicting identities), and C3 (workspace-header requiredness). No criterion
becomes covered merely because this proposal mentions it. Newer parallel
runner/annotation work, including coordinator ADR 0018, is outside this baseline;
reconcile D8/D24 with that work before recording a decision.

## 1. D3 — Local browser writes and request authority

**Contract.** Architecture §7 permits unauthenticated local mode on loopback;
LC §4.4 accepts multipart ingest. Neither makes a browser-origin/Host admission
rule. LC §7.3 uses request authority when `ORRERY_PUBLIC_URL` is absent.

**Today.** `crates/orrery-api/src/lib.rs:router` installs observation middleware,
not an Origin/Host gate. `auth/mod.rs:authenticate_local` selects the local
workspace. `attachments.rs:signed_attachment_url` uses the supplied base; the
URL token is not a substitute for authenticating a browser write. Auth test
`crates/orrery-api/tests/auth.rs:local_mode_acts_in_the_default_workspace_and_still_checks_keys`
checks workspace/key behavior, not DNS rebinding. No browser attack was executed.

**Options / recommendation.** Retain loopback-only protection; require keys even
locally; or add authority and browser-origin checks. Recommend the last: preserve
keyless native SDK development while preventing ambient browser writes and
hostile attachment URL construction. CORS response headers alone do not prevent
a simple multipart POST.

**Decision effect.** Add to architecture §7 / LC §§2,7.3: “Local-mode HTTP accepts
only configured loopback authorities; a request carrying Origin must match the
configured UI origin or an explicit allowlist; `null` and other origins receive
403 before body processing. Forwarded headers do not establish authority.”
Explicit remote deployment/public origins require configuration; validate actual
Host against that configuration even when a public URL is configured. ADR **yes**
(local trust boundary). Code: shared HTTP admission middleware and authority
parser; include the metrics listener where applicable. Tests: simple multipart,
preflight, IPv4/IPv6/ports, duplicate/malformed Host, absent Origin native SDK,
malicious Origin with a key, signed URL bases. Oracle: HTTP policy assertions,
no merge-model change. **AC:** TEN-011, TEN-012, TEN-021, SEC-013.

## 2. D5 — Credential references, job-key reads, and foreign query scopes

**Contract.** OpenAPI credential DELETE does not fully enumerate its conflicts;
architecture §7 / ADR 0014 grants jobs only named resources. LC §9 does not
explicitly choose foreign project query behavior. AC §28.4 already specifies
403 for LangSmith reads by job keys; this part is contract reconciliation, not
a proposal to expand job rights.

**Today.** `crates/orrery-api/src/v1/credentials.rs:stored` maps an evaluator FK
conflict to 409; `crates/orrery-meta/src/credentials.rs:delete` performs the
constrained deletion. `auth/mod.rs:authenticate` rejects job keys on Tenant
handlers; `langsmith/query.rs:query` and `langsmith/runs.rs:read_run` use Tenant.
`langsmith/query.rs:sessions_scope` discards inaccessible/nonexistent project IDs;
no surviving project yields an empty result. These are workspace-scoped lookups.
`crates/orrery-api/tests/credentials.rs:credentials_are_write_only_and_checked`
exercises credential validation; it is not proof of every future runner reference.

**Options / recommendation.** Force-delete credentials versus reference-protected
delete; expand job reads versus an explicit allowlist; 400/404 versus empty
foreign query scopes. Recommend **409 for live configuration references**,
**403 for all LangSmith job-key reads**, and **empty results for missing/foreign
query projects** (mixed lists return accessible projects only). This preserves
least privilege and indistinguishable nonexistent/foreign IDs without breaking
SDK list semantics. A pinned historical job alone must not indefinitely prevent
credential removal; subsequent use fails explicitly (D24).

**Decision effect.** Add these three sentences to OpenAPI credential DELETE,
LC §2.2/§9, and the grant table respectively. ADR **no** (clarify ADR 0014;
update it only if its allowlist changes). Code: extend reference checks to live
runner targets when built; retain current query/auth behavior. Tests: all
F-GRANT routes including reads, nonexistent/foreign/mixed session lists,
evaluator and runner credential races, deletion after release. Oracle: explicit
HTTP status/scope expectations, no payload policy. **AC:** BYK-012, WRK-008,
WRK-009, TEN-004, TEN-005; F-GRANT.

## 3. D24 — Deleting a dependency while work is in flight

**Contract.** AC §28.6 F-DEL is a list of unresolved outcomes; DM §§10–12,
architecture §§5.4–5.5 and ADR 0016 establish references/revisions but not a
complete cross-store deletion protocol. SQL foreign keys alone do not define
soft deletion.

**Today.** `crates/orrery-meta/src/projects.rs:delete` and
`datasets.rs:delete` only set `deleted_at`; their FK delete actions do not run.
`crates/orrery-api/src/v1/projects.rs:delete` invalidates the project cache but
leaves runs in trace storage; it does not erase their data.
`crates/orrery-eval/src/scheduler.rs:context` resolves project/dataset scan scopes;
there is no universal deletion fence across these operations.
`crates/orrery-meta/src/evaluators.rs:delete_with` deletes rules, soft-deletes the
evaluator and releases its credential. `crates/orrery-queue/src/rules.rs:cancel_rule_jobs_with`
and migration `0010_job_leases.sql` provide queued cancellation and physical-FK
SET NULL behavior. `v1/proxy.rs:chat_completions` returns 422 for a missing
credential. `auth/mod.rs:authenticate_worker` checks token validity;
`crates/orrery-queue/src/lifecycle.rs:reap` recovers expired leases.
Runner/AQ operations are 501 here. The complete 16-way race matrix has **not**
been verified by execution or by individual existing tests.

**Options / recommendation.** Cascading cancellation, indefinite pinned operation,
or resource-specific fences. Recommend resource-specific fences: deletion stops
new business work, historical results remain inspectable, already leased work
finishes only where its immutable inputs and permitted output target survive.
No worker may recreate a deleted resource ID as a side effect.

The following table is the proposed normative F-DEL replacement, not a claim
that current code implements it. “Fence” means deletion and job admission have a
shared transactional check; asynchronous cleanup alone is insufficient.

| F-DEL | Proposed contract sentence |
| --- | --- |
| 1 Project → online rule | Deleting a project disables its rules and fences new jobs before acknowledging deletion; queued jobs are cancelled. |
| 2 Project → AQ item | Items targeting the deleted project are unavailable, `next` skips them, and submission returns 404. |
| 3 Project → experiment | Deleting an experiment project cancels its runner and queued work; SDK writes naming that ID fail under normal ingest rules; comparison returns 404, never 5xx. |
| 4 Project → deferred ingest | Deferred operations retain the LC §4.7 resolution deadline and name/default fallback, never resurrect the deleted ID; explicit deleted IDs follow the documented rejection policy. |
| 5 Dataset → rule | Deleting a dataset disables its rules and fences further jobs against its examples. |
| 6 Dataset → runner | Pending targets terminate with `dataset_deleted`; leased targets may finish only from already materialized input, and missing input is a non-retryable terminal error. |
| 7 Dataset → AQ default | Queue metadata remains readable; a submit requesting the deleted default dataset returns 404 before feedback or item-state writes. |
| 8 Dataset → from-runs write | Dataset deletion and example commit serialize: deletion first gives 404 with no example; commit first may succeed and is then hidden by deletion. |
| 9 Evaluator → rule | Deleting an evaluator removes its rules and cancels queued jobs; leased jobs retain their pinned revision. |
| 10 Evaluator → leased job | A leased job may read its pinned revision and produce its deterministic feedback once while its grant and target remain valid. |
| 11 Credential → configuration | A credential referenced by a live evaluator or runner configuration cannot be deleted (409). |
| 12 Credential → old job | After live references are released, deletion is allowed; a later proxy call returns 422 and the worker records non-retryable credential-unusable feedback. |
| 13 Feedback config → feedback | Without a config, new feedback is untyped; deletion never retroactively invalidates feedback, but an active rubric reference blocks config deletion with 409. |
| 14 AQ → reservation/items | Deleting a queue removes its items/reservations and makes later submissions 404; previously submitted feedback remains. |
| 15 Rule/experiment → job | Deletion clears job `rule_id`/`experiment_id` associations without deleting job history, including soft deletion; keep immutable provenance separately. |
| 16 Worker token → lease | Revocation rejects subsequent worker requests (401); abandoned leases expire and are reaped normally. |

**Decision effect.** Add this outcome table to DM §12 with links from affected
OpenAPI DELETE operations; distinguish metadata tombstones from trace/blob erasure.
ADR **yes** (cross-store lifecycle, snapshot retention and deletion fences).
Code: transactions/fences, scheduler liveness checks, runner terminalization,
AQ checks and retry-safe cleanup/outbox; do not require atomic Postgres/ClickHouse
commit. Tests: all 16 rows, both race orders, crash/retry, tenant isolation and
“no new job after fence.” Oracle: explicit state transitions and operation
linearization; do not turn unobserved races into deterministic predictions.
**AC:** QUE-021, WRK-008, BYK-012, EVL-006, EVL-007, AQ-003, AQ-006, DST-018,
RUN-003–RUN-007, TEN-004; F-DEL all rows. Reconcile AQ reservations with ADR 0018.

## 4. D23 — Finished-job retention and idempotency lifetime

**Contract.** Architecture §9 defines queue lifecycle but no retention horizon;
QUE-026 expressly leaves it undecided. Enqueue idempotency is workspace-scoped,
not described as expiring.

**Today.** `crates/orrery-queue/src/lifecycle.rs:complete`, `fail`, `cancel` and
`reap` retain rows; `enqueue.rs:enqueue` relies on the unique idempotency
key. No terminal-job retention sweep was found in queue/server source.
`crates/orrery-queue/tests/queue.rs:enqueue_is_idempotent_per_workspace` tests
deduplication, not a
24-hour growth/retention policy. Long-run row/index growth was not measured here.

**Options / recommendation.** Keep everything; TTL-delete full rows; compact full
jobs while retaining deduplication receipts. Recommend **compaction with durable
workspace-scoped receipts**: default 30 days of terminal-job detail, retained
aggregate audit/provenance and deduplication identity until workspace erasure.
Never prune active leases, runner dependencies or pins still needed by work.
Naive TTL deletion would let a backfill execute and charge for an old job again.

**Decision effect.** Add to architecture §9 / job API: “Terminal-job detail is
retained for 30 days by default; thereafter detail lookup returns 404, while a
compact receipt preserves its idempotency key, outcome and provenance until
workspace erasure; re-enqueue returns the original identity without execution.”
Document manual retry after compaction as 409, and how operators extend retention.
ADR **yes** (retention, privacy, retry semantics). Code: receipt-aware enqueue,
bounded compactor, pin checks and deletion integration. Tests: cutoff ±1 µs,
concurrent enqueue/prune, replay/backfill, workspace erasure, growth soak.
Oracle: explicit compaction/receipt transition, no real-time sleeps. **AC:**
QUE-001, QUE-015, QUE-020, QUE-021, QUE-026; RB-H04. Thirty days is a proposed
operational default, not a measured capacity result.

## 5. D1 / IO G1 / oracle G1 — Canonical JSON and numeric fidelity

**Contract.** DM §4.1 says “canonical JSON text: compact UTF-8” without defining
key order or numeric representation; §8.1 measures the offload threshold on
those bytes. MRG-039 characterizes sorted keys but is not the missing contract.

**Today.** `crates/orrery-ingest/src/json.rs:parse` delegates to core parsing;
`canonical` serializes `serde_json::Value`, with sorted maps. Test
`canonical_text_is_compact_sorted_utf8` checks ordering/UTF-8. Workspace
`serde_json` enables `unbounded_depth`, not `arbitrary_precision` or
`preserve_order`; payload numbers are therefore constrained by that value model.
A standalone probe against the compiled dependency (not an HTTP test) found
`18446744073709551616` and `18446744073709551617` both serialize as
`1.8446744073709552e+19`, `1e400` fails parsing, `-0` becomes `-0.0`, and
`1e0` becomes `1.0`; duplicate object keys keep the last value. Oracle G1
instead uses exact integers/Decimal with representation preservation. These
byte-level differences are not covered by the existing string-only test.

**Options / recommendation.** Freeze lossy binary64 normalization; preserve raw
JSON; or canonicalize structure while preserving number tokens exactly.
Recommend the third: sort object keys by Unicode scalar order, compact UTF-8,
last duplicate key wins, preserve valid JSON numeric lexemes (including `-0`,
`1.0`, exponent spelling and integers beyond UInt64). Payloads are customer
evidence, not schema-typed numeric metrics; silent rounding harms replay and
debugging. Keep raw archive bytes separately. JS numbers already rounded before
transmission cannot be recovered by the server.

**Decision effect.** Add that exact policy to DM §4.1, explicitly excluding
schema-typed timestamps/counts/prices and rejecting non-JSON NaN/Infinity tokens.
“Canonical” then means structural canonicalization, not equality of `1`/`1.0`
bytes. ADR **yes** (stored bytes and mapping-rule version). Code: lossless payload
parsing/serialization across run, example and multipart paths, versioned replay;
never silently rewrite old archives. Tests: SDK round trips, duplicate keys,
large integers, exponent extremes, signed zero, and 65,535/65,536/65,537-byte
boundaries after normalization. Oracle: replace Decimal reserialization with
exact lexeme preservation or explicitly mark unsupported byte comparisons until
implemented. **AC:** MRG-034, MRG-039, MRG-040, DST-019, OFF-001, LIM-014.

## 6. Oracle O2 — Physical duplicates versus replay idempotency

**Contract.** DM §5.5 defines `event_count` as “number of events (including
duplicates)”; §§5.3,8.4 and MRG-018 promise replay changes nothing. Both cannot
mean all read fields if replay appends the same event again.

**Today.** `crates/orrery-core/src/run/merge.rs:merge` increments the count for
every row; its duplicate property test explicitly doubles it while keeping
values. `crates/orrery-ingest/src/pipeline/replay.rs:replay_record` restores IDs,
receive times and sequence blocks, then processes the request. It does not make
the raw MergeTree globally unique. Replay command modes and create conflict
handling can avoid some duplication; they do not establish count idempotency
for arbitrary repeated rows. Oracle defaults to physical rows.

**Options / recommendation.** Distinct event-ID count; storage-level deduplication;
or explicitly exempt physical diagnostics from replay invariance. Recommend
**keep the physical diagnostic and narrow the invariant**. Retries with new IDs
remain visible; restore/replay correctness concerns merged customer fields,
not how many physical rows were processed. A distinct logical count could be
added separately without silently changing the existing counter.

**Decision effect.** Replace the blanket sentence in DM §§5.3,8.4: “Replaying an
identical event preserves merged values, identity and event/receive-time extrema;
`event_count` counts physical rows and may increase when replay appends duplicates.”
Clarify fresh-target replay separately. ADR **no**. Code: none required for this
choice; audit documentation/response descriptions. Tests: repeated update and
OTLP archive replay, both views, fresh versus existing targets, same winner bytes.
Oracle: retain `rows`, compare counts by delivery multiplicity. **AC:** MRG-012,
MRG-013, MRG-018, MRG-019, MRG-023.

## 7. Oracle O5 — Overlapping token-price details and rounding

**Contract.** DM §9 specifies greedy consumption and half-up nano-dollar
rounding, but not traversal order or whether amounts are rounded per detail
or after summing a prompt/completion part.

**Today.** `crates/orrery-core/src/pricing.rs:cost` iterates a `BTreeMap`, caps each
detail by remaining tokens, sums `UsdPerMillion::cost_nanos` for each component
and the residual. Ordering is lexicographic and rounding is per component.
Its test `costs_follow_the_greedy_breakdown` exercises greedy arithmetic; the review did not
establish SDK behavior for overlapping detail counts. There is no cloud oracle.

**Options / recommendation.** Insertion order, reject overlaps, or lexicographic
priority; per-component or per-part rounding. Recommend **lexicographic detail
keys and per-component half-up rounding**, retaining current deterministic
behavior independent of JSON object order. Document that overlaps are consumed,
not additive; explicit future priority fields would need a versioned price row.

**Decision effect.** Add to DM §9: “Price matching detail keys in ascending
Unicode scalar order, cap each by remaining tokens, round each detail amount and
the residual separately half-up to 1e-9 USD, then sum the rounded components.”
ADR **no**. Code: retain ordered maps. Tests: reordered JSON keys, overcommitted
details, zero-price details, half-nano ties where the two rounding modes differ,
replay with pinned price rows. Oracle: select lexicographic/per-component policy.
**AC:** CST-008, CST-011, CST-017.

## 8. Oracle O7 — Integral floats and token-count overflow

**Contract.** DM §9 accepts non-negative integer OTLP floats, says negative or
non-integer counts are dropped, and derives a missing total from the parts.
LangSmith `3.0` and overflow of that sum are not explicit.

**Today.** `crates/orrery-core/src/usage.rs:count` uses `as_u64` for LangSmith;
`lenient_count` also admits finite integral floats for OTLP. `TokenUsage::normalized`
uses `checked_add`, leaving total absent on overflow. Tests
`invalid_counts_and_costs_are_dropped` / `otel_usage_drops_invalid_values` cover
invalid types; they do not define every boundary as an external contract.

**Options / recommendation.** Lexical integers only, mathematical integral values,
or coercion of strings/fractions. Recommend **finite mathematical integers in
[0, 2^64−1] for both protocols**, no string/fraction coercion, and absent derived
total on overflow while retaining valid parts. SDKs serialize equivalent numeric
values differently; ingest should not lose valid usage because of `3.0`.

**Decision effect.** Add this sentence to DM §9; make overflow explicit rather
than saturating or wrapping billing data. ADR **no**. Code: share checked count
conversion, coordinated with D1's lossless numbers. Tests: 3/3.0/3e0, fractions,
negative/huge/nonfinite values, UInt64 endpoints, overflowing sum and producer
supplied total. Oracle: enable integral-float LangSmith policy and represent an
overflowing derived total as absent, not an exception. **AC:** CST-001–CST-003.

## 9. Oracle O4 — Cycles and conflicting run identities in trace trees

**Contract.** DM §§3.1,5.5,6 defines immutable identities, depth and placeholders,
but does not specify cycles or which duplicate identity contributes to a tree.
MRG-026 already chooses start-bearing identity, else most recently changed.

**Today.** `crates/orrery-core/src/trace.rs:build_trace_tree` keeps the first row
for a duplicate run ID; `flatten` roots the earliest unreachable cycle node and
`walk` skips visited nodes. Tests `parent_cycles_do_not_hang_or_lose_runs` and
`duplicate_rows_and_bad_stored_orders_are_tolerated` assert bounded preservation.
`crates/orrery-storage/tests/traces.rs:a_run_split_across_projects_reads_as_its_start_everywhere`
asserts start-bearing identity selection. The builder alone does not enforce
the storage selector, so input-order independence is not automatic.

**Options / recommendation.** Reject entire traces, leave cycles opaque, or render
a deterministic spanning forest while retaining stored edges. Recommend the
last: broken instrumentation must not hide long-running worker evidence.
Resolve identities before graph construction with the documented start/recency
rule and a final lexicographic full-identity tie-break; root each remaining cycle
at its smallest `(start_time, run_id)` node. Expose a cycle/identity-conflict flag
rather than presenting the repair as a true parent relation.

**Decision effect.** Add those sentences to DM §5.5/§6 and define depth against
the rendered forest while preserving raw parent IDs. ADR **yes** (identity
selection and graph repair across future storage engines). Code: shared stable
selector, bounded traversal and additive anomaly metadata. Tests: self/two-node
cycles, tails, row permutations, duplicate identities and rollup consistency.
Oracle: implement forest policy after independent identity selection; stop
rejecting all cycles once approved. **AC:** MRG-025, MRG-026, MRG-031, CST-018.

## 10. C2 — Feedback filing when a run ID has conflicting identities

**Contract.** DM §10 / FBK-002 says feedback is filed under the stored run at its
first write and never moves; DM §3.1 permits conflicting identity rows. Which
row supplies initial filing is not explicit.

**Today.** `crates/orrery-ingest/src/feedback/writer.rs:create` delegates filing
to storage. `crates/orrery-storage/src/ch/feedback.rs:prepare_feedback_rows` resolves run
references using `locations`, which retains the first start-bearing identity
and otherwise replaces the candidate as it iterates;
the coverage map has ordinary early/unfiled feedback assertions, but no assertion
establishing a deterministic winner for tied conflicting identities during
first filing. **The complete concurrent filing path was not verified here**;
do not infer it from run-detail selection alone.

**Options / recommendation.** Caller hints always win; reject ambiguity; or use
the shared O4 identity selector at first successful write. Recommend the last,
with hints only when no stored identity exists. It gives SDK feedback a stable
home while preserving historical attribution and tenant isolation.

**Decision effect.** Add to DM §10: “Initial run-feedback filing uses the same
deterministic identity selector as run detail at the first successful write;
absent a stored identity it uses validated hints, then unfiled defaults; later
identity arrivals never refile the feedback ID.” ADR **yes**, in O4's shared
identity ADR (not a separate overlapping ADR). Code: centralize selector and
serialize first-write filing by feedback ID. Tests: start arriving after feedback,
conflicting projects/traces, equal-recency ties, concurrent duplicate IDs,
workspace isolation and replay. Oracle: explicit first-write identity snapshot,
not whichever row its container happens to iterate. **AC:** FBK-002, FBK-003,
MRG-026, TEN-005, TEN-006.

## 11. D8 — Runner failures/duplicate evaluation and annotation submissions

**Contract.** Architecture §5.5 / ADR 0017 includes both runner evaluator jobs
and dataset rules. OpenAPI `ExperimentCreate` and annotation submit/rubric
operations leave missing variables, duplicate sources, reservation/submit
atomicity and default dataset use incomplete. AQ-003/006 already require config
validation and second-submit 409.

**Today.** `crates/orrery-api/src/v1/mod.rs:table` registers these operations via
`later` (501); `crates/orrery-core/src/runner.rs` has target/config validation,
not execution. `crates/orrery-eval/src/jobs.rs:evaluate_run` and
`orrery-core/src/rule.rs:idempotency_key` give rule evaluation its own identity.
No runner/AQ end-to-end semantics can be proven on this branch. The coordinator
has newer reservation work: **ADR 0018 must be reconciled, not superseded on the
basis of this old implementation**.

**Options / recommendation.** Globally deduplicate evaluators or keep each trigger;
fail experiment creation or record per-example failure; optimistic submission or
lease plus transaction. Recommend independent, provenance-labelled rule/runner
evaluations (each has its own deterministic feedback ID), and a non-retryable
failed target run/result for missing input variables, with no provider call.
For AQ, use the coordinator's fenced reservation design, one accepted submission
per item, required rubric checks, and explicit opt-in to dataset creation; a
queue default chooses the dataset only when the caller opts in.

**Decision effect.** Add those sentences to architecture §5.5 and the runner/AQ
OpenAPI schemas. “A repeated submission is 409 and cannot duplicate feedback or
examples; failed validation has no side effects.” Preserve submitted feedback
on queue deletion. ADR **yes**: supplement ADR 0017 and reconcile ADR 0018;
separate trigger identities are deliberate, not accidental duplicate billing.
Code: target execution/terminal result, distinct trigger provenance, reservation
fences and durable retry-safe submission (including archive writes). Tests:
RUN-006/007, dual triggers and revisions, concurrent reviewers, crash after
archive/write, stale reservation, missing rubric keys, default/explicit dataset.
Oracle: model each trigger and fenced submission independently. **AC:**
RUN-003, RUN-004, RUN-006, RUN-007, AQ-003, AQ-005–AQ-007.

## 12. D9 — Thread-level online evaluators

**Contract.** Scenario catalog SC §6.4 row 6 asks for thread evaluation;
architecture §5.4 and DM §11 define rule jobs for **runs**, without a thread
snapshot/completion condition. A scenario does not itself expand v1.

**Today.** `crates/orrery-eval/src/scheduler.rs:scan` reads changed runs;
`jobs.rs:evaluate_run` grants a run/trace. `crates/orrery-core/src/rule.rs:RuleTarget::kind`
selects project/dataset/experiment scope, not evaluation of an entire thread.
Thread grouping and feedback support do not establish thread evaluation support.

**Options / recommendation.** Evaluate on every turn, after idle time, only on
explicit completion, or defer. Recommend **explicitly defer thread evaluation
from v1**; preserve a future snapshot/version trigger and bounded context window.
An unbounded conversation has no natural final event and idle time is not proof
of completion for long-running agents.

**Decision effect.** Add to architecture §5.4 / evaluator schema: “v1 online
rules evaluate individual runs; thread-level evaluation is unsupported and
requires a future versioned thread-snapshot trigger.” ADR **no** (scope
clarification; future design requires one). Code: reject any advertised thread
kind, no synthetic per-turn substitute. Tests: unsupported-kind rejection;
mark SC §6.4 row 6 deferred rather than passing it using a run evaluator.
Oracle: no thread-job policy in v1. **AC:** EVL-015, EVL-017, EVL-027,
THR-001, THR-007 (latter two remain supported, not proof of evaluation).

## 13. C1 — Time authority, scheduler bounds and test control

**Contract.** DM §11 derives experiment state from activity; architecture §5.4
promises grace/settle behavior and §9 lease expiry. EVL-028's “plus at most one
tick (2 s)” is stronger than a scheduler scanning paginated work under load.
No contract separates a logical boundary from a service-level latency target.

**Today.** `crates/orrery-core/src/experiment.rs:derive_status` accepts `now`;
`crates/orrery-eval/src/scheduler.rs:tick` reads wall time and has a bounded work
budget; queue `lifecycle.rs:db_now` / lease SQL use Postgres transaction time.
[time-sources.toml](../../tests/registry/time-sources.toml) inventories 492 anchors
and their controls; these are not one virtual clock. Existing tests exercise
pure status boundaries and queue expiry helpers, not a universal 2-second SLO.

**Options / recommendation.** Wall-clock sleeps, one fake global clock, or
explicit domain clocks and separate latency objectives. Recommend the third:
server-receive time for activity, Postgres time for lease fencing, monotonic time
for elapsed deadlines; injected time at domain boundaries in tests. Keep the
1-hour/5-minute SDK experiment heuristic for compatibility, but reserve explicit
liveness/heartbeat state for future long-running workers rather than treating
SDK heuristic completion as termination of an agent.

**Decision effect.** Clarify architecture §§5.4,9: “Grace is an eligibility
boundary; the 2-second tick is a configured cadence, not a per-run latency bound
under backlog; report queue/watermark lag separately.” DM §11 retains exact
threshold comparisons and late-event reopening. ADR **yes** (time authority and
future liveness); record test-control requirements in testing docs. Code:
injectable scheduler wall/monotonic adapters, keep database lease authority;
never add a public production clock-advance endpoint. Tests: exact thresholds,
clock skew, slow writes beyond the settle horizon, backlog/fairness, expiry
versus heartbeat race; separately measure latency. Oracle: explicit clock inputs,
no sleeps or cross-domain clock substitution. **AC:** EXP-004, EXP-005, LIM-051,
EVL-019, EVL-028, QUE-012, QUE-013, MRG-024. Bounded settle delay is not proof
that arbitrarily delayed writes are eventually evaluated; specify a reconciliation
policy if that stronger guarantee is required.

## 14. D2 — Missing master key

**Contract.** Architecture §8 / BYK-002 refuses storing/using credentials without
a master key, but the operation status is underspecified.

**Today.** `crates/orrery-api/src/v1/credentials.rs:keys` produces
`ErrorCode::Unavailable` (503); `undecryptable` produces 422 for an unusable
stored secret. `crates/orrery-api/tests/credentials.rs:credentials_are_write_only_and_checked`
includes missing-key rejection; this is configuration absence, not bad user input.

**Options / recommendation.** 400/422 caller error, 501 unsupported feature, or
503 configured service unavailable. Recommend **503 `unavailable` for missing
master key**, retaining **422 for an existing undecryptable credential**;
metadata-only reads/deletion remain possible. Operators can repair configuration
without changing a client's valid request.

**Decision effect.** Add that sentence to OpenAPI create/update/test/proxy
responses and architecture §8. No invented Retry-After duration when recovery
is operator-controlled. ADR **no**. Code: audit all secret-using paths for the
shared guard and no writes before failure. Tests: create/secret update/test/proxy
without wrapper, distinguish wrong wrapper/shredded key, verify no secret/data
write. Oracle: status classification only. **AC:** BYK-002, BYK-008; proxy secret-use paths.

## 15. D4 — Proxy streaming and model mismatch

**Contract.** OpenAPI proxy request and LLM-002 refuse streaming and a model
outside the job grant, without unambiguous individual status codes.

**Today.** `crates/orrery-api/src/v1/proxy.rs:request_body` returns validation
400 for streaming, 403 for model mismatch, and checks streaming first. It accepts
absent/null/false stream and defaults absent/null model. Unit test
`requests_are_checked_and_get_the_jobs_model` checks request validation.

**Options / recommendation.** One validation code for both, or distinguish input
shape from grant violation. Recommend **400 for unsupported streaming, 403 for
a different model**; authenticate before either. Document current precedence
when both are wrong so tests do not guess. Neither should call the provider.

**Decision effect.** Add the preceding sentence plus null/default behavior to
OpenAPI proxy. ADR **no**. Code: retain current logic. Tests: both-invalid request,
malformed model type, expired key and no provider/reservation side effects.
Oracle: ordered HTTP validation policy, no LLM output oracle. **AC:** LLM-002,
WRK-009.

## 16. D7 — Response, listener, role and metric reconciliation

**Contract.** LC §6's feedback DELETE table permits 200/204; architecture §4/§15
and the role matrix need an explicit dedicated-metrics rule and signed-download
rule. LC §4.7 names `orrery_ingest_unresolved_project_total` as observable.

**Today.** `crates/orrery-api/src/langsmith/feedback.rs:delete` returns 200 `{}`;
`langsmith/datasets.rs:delete` returns 204; native feedback creation returns 201.
`crates/orrery-server/src/lib.rs:serve_all` moves `/metrics` off the main listener
when a dedicated listener is configured. `crates/orrery-api/src/lib.rs:router`
mounts signed downloads whenever a URL signer exists, including ingest with a
configured key (even worker with an explicitly supplied key).
`crates/orrery-ingest/src/counters.rs:unresolved_project` updates
an atomic counter exposed by `snapshot`; no export of the named Prometheus metric
was found. `counters_add_up` checks memory values, not the scrape contract.

**Options / recommendation.** Change implementation to broad tables, or narrow
the tables and implement the missing metric. Recommend **200 `{}` feedback
DELETE, 204 dataset DELETE, 201 native/200 LangSmith feedback POST; dedicated
metrics only on its listener; signed downloads on all/api/ingest with a signer,
not worker; export the unresolved-project counter**. Stable response shapes help SDKs;
separate metrics exposure is useful for SaaS. Do not call an in-memory counter
a delivered observability feature.

**Decision effect.** Put those exact rules in LC §§6–7, architecture §§4,15 and
OpenAPI where applicable, explicitly disabling the worker-role download route
even if a signing key is supplied.
ADR **no**. Code: metric registration/export and role-gating signed downloads.
Tests: pinned SDK delete methods, every role × signer setting, main/dedicated
listeners, default-project fallback followed by a scrape. Oracle: exact response
and route matrix; counter delta after eventual completion. **AC:** FBK-007,
FBK-022, ING-040, ING-041; AC §§28.5,31.14. Source review of Python 0.14.13
`langsmith/client.py:delete_feedback` / `delete_dataset` and JS 0.11.2
`langsmith/lib/client.js:deleteFeedback` / `deleteDataset` found status checks
without a required JSON result. These SDK calls were not executed here.

## 17. D6 / IO G2 / oracle G2 — Meaning of `has_start`

**Contract.** DM §5.5 says “a LangSmith create was received”; §5.1 also calls
an open OTLP span a start. This is a genuine text/implementation conflict.

**Today.** `crates/orrery-core/src/run/merge.rs:merge` sets the flag for any
`EventKind::Start`; OTLP normalization emits that kind for an open span.
The merge tests check start versus end, not a LangSmith-only distinction.
Oracle's default is LangSmith-only, with `all_starts` available.

**Options / recommendation.** Make the flag protocol-specific or name its event
meaning. Recommend **any normalized start event**; a completed OTLP end-only
span remains false. This supports open worker spans without coupling storage
bookkeeping to an ingest brand. LangSmith create-conflict behavior must be
specified/tested separately if it needs protocol provenance.

**Decision effect.** Replace DM §5.5 with “`has_start` is true when any normalized
start event was received, including an open OTLP span.” ADR **no**. Code: retain
merge semantics, audit duplicate-create checks for cross-protocol identities.
Tests: LS create, open/completed OTLP, child-before-parent, LS-after-OTLP collision.
Oracle: select `all_starts`; preserve prior policy for older mapping versions.
**AC:** MRG-014, MRG-023, MRG-040.

## 18. Oracle O1 — Naive timestamps and submicrosecond precision

**Contract.** LC §4.2 / DM §3.1 say RFC3339/microseconds, without explicitly
covering naive timestamps or finer fractions. Some SDK-produced timestamps need
compatibility handling; accepting them must not depend on host timezone.

**Today.** `crates/orrery-core/src/time.rs:Timestamp::parse` accepts timezone-less
`T` datetimes as UTC and truncates to microseconds; `from_unix_nanos` truncates
OTLP units. `parses_the_formats_the_sdks_send` asserts offset and naive forms.
Oracle requires offsets by default and truncates fractions.

**Options / recommendation.** Strict offset-only, local-time interpretation, or
naive-as-UTC. Recommend **naive-as-UTC on the documented compatibility timestamp
inputs and truncation to the containing microsecond**, with an explicit timezone
for emitted values. Never use the server's local timezone. Other fields such as
dataset `as_of` must retain their separately documented accepted formats.

**Decision effect.** Add the exact accepted naive grammar and truncation sentence
to LC §4.2 / DM §3.1; specify all shared-parser surfaces, rather than accidentally
broadening them. ADR **no**. Code: retain parser, review pre-epoch truncation
consistency. Tests: offsets, naive, 7–9 fractional digits, pre-epoch and window
boundaries, SDK serialize/read. Oracle: allow naive UTC on those surfaces;
retain offset requirement elsewhere. **AC:** MRG-002–MRG-004, MRG-021; IO time
normalization cases.

## 19. Oracle O3 — Error strings use JSON bytes for offload

**Contract.** DM §4.1 calls `error` a string; §8.1 applies canonical JSON size
to all payload fields. Raw error text versus quoted/escaped JSON changes the
threshold and previews.

**Today.** `crates/orrery-ingest/src/langsmith/fields.rs:normalize` wraps the error
in `Value::String` before `payload`; `payloads_become_canonical_text` asserts
quoted/escaped storage. Oracle `error_encoding="json"` matches that policy.

**Options / recommendation.** Raw UTF-8 error text or JSON string serialization.
Recommend **JSON string serialization**, consistent with the other payloads;
public SDK error values remain decoded strings, not double-encoded strings.

**Decision effect.** Add to DM §8.1: “An error payload is measured and stored as
a canonical JSON string, including quotes and escapes; full-value API reads
decode it once, while previews may be truncated JSON text.” ADR **no**. Code:
retain normalization, audit all error read/offload paths. Tests: quote/backslash/
newline-heavy errors at byte thresholds and native/SDK full reads. Oracle:
freeze `json` for this mapping version. **AC:** MRG-034, MRG-017, OFF-001, LIM-014, LIM-015.

## 20. D6 / IO G5 — Exact rule-sampling algorithm

**Contract.** DM §11 describes first-eight-byte SHA-256 sampling but not all byte
encoding/comparison details; architecture §5.4 says deterministic hash sampling.

**Today.** `crates/orrery-core/src/rule.rs:sampled` hashes ASCII
`orrery/rule-sample/v1` followed by the two UUIDs' 16 raw bytes, reads the first
eight bytes big-endian, converts to binary64, divides by 2^64, and compares `<`
to the rate; rate ≥1 is always true. `sampling_follows_the_documented_hash`
checks the boundary using the same arithmetic, not a published independent vector.

**Options / recommendation.** Text UUIDs, integer threshold, or freeze the current
algorithm. Recommend **freeze the current version including binary64 rounding**,
and publish cross-language vectors; changing sampling silently can reclassify
historical worker traces and change evaluation spend. A more exact integer
threshold would be a new sampling version, not an invisible bug fix.

**Decision effect.** Add the preceding byte/arithmetic sequence to DM §11 and
state strict inequality, UUID order `(rule_id, run_id)` and rate endpoints.
ADR **no**. Code: none. Tests: fixed UUID/digest/decision vectors, values at and
around a threshold, rate 1, multiple runtimes. Oracle: implement independently
from the published algorithm and vectors. **AC:** EVL-016, EVL-030.

## 21. D6 / IO G4 — Quantiles above 8,192 observations

**Contract.** OpenAPI `StatsBucket`, DM §11 experiment aggregates and STA-003
promise exact interpolation through 8,192, then a deterministic run-ID sample;
the portable sample selection algorithm is absent.

**Today.** `crates/orrery-storage/src/ch/stats.rs:stats_rows` supplies a run hash
to ClickHouse `quantilesDeterministicIf` (`cityHash64(run_id)` supplies the hash). Test
`crates/orrery-storage/tests/stats.rs:percentiles_of_many_runs_are_the_same_on_every_read`
checks repeatability on 160,000 runs and a broad median bound, not the exact
sample or a distribution-free rank guarantee. The internal reservoir/hash
algorithm was **not verified from ClickHouse source in this review**.

**Options / recommendation.** Bind contracts to a ClickHouse version, promise
only statistical accuracy, or define a portable deterministic sample.
Recommend **a versioned bottom-8,192 sample ordered by SHA-256 of domain-separated
full run identity**, then R7 interpolation on the selected values. Keep all
eligible non-null measurements when n≤8,192. Hash exactly ASCII
`orrery/quantile-sample/v1` plus NUL, the metric name (`latency_ms` or
`first_token_ms`) plus NUL, then workspace/project/trace/run UUIDs in that order
(each 16 bytes in network order), then start time as signed big-endian i64 Unix
microseconds. Tie-break digest collisions by those encoded identity bytes.
This is reproducible across future engines and query plans.

**Decision effect.** Add a named `orrery/quantile-sample/v1` algorithm and the
exact encoding above to DM, reference it from OpenAPI, and label this as a
**proposed change**, not a description of ClickHouse today. ADR **yes** (portable
aggregation). Code: implement mergeable bottom-k state or equivalent bounded
aggregation; benchmark before committing to rollout. Tests: 8,191/8,192/8,193,
partition/merge permutations, heavy tails, cross-engine golden samples and memory.
Oracle: keep current refusal for exact >8,192 predictions until implemented;
then implement this algorithm. **AC:** STA-003, STA-006, STA-009, EXP-009.

## 22. D6 / IO G6 / oracle L2 (buckets) — Bucket alignment and empties

**Contract.** OpenAPI stats / STA-001–004 gives half-open ranges and contiguous
buckets, but not explicit UTC epoch alignment, partial edges or every empty value.

**Today.** `crates/orrery-core/src/stats.rs:StatsInterval::bucket_start` aligns
by interval; `StatsQuery::bucket_starts` includes the buckets intersecting the
range. `crates/orrery-storage/src/ch/stats.rs:read_project_stats` fills missing
buckets with `StatsBucket::empty`: zero counts/tokens, null rates/quantiles/costs.
`stats_bucket_counts_latencies_and_model_usage` exercises counts and aggregates.
Oracle L2 currently tolerates omitted empties, which is looser than STA-002.

**Options / recommendation.** Request-relative versus UTC epoch boundaries;
sparse versus dense response. Recommend **UTC epoch-aligned dense buckets**,
with first/last aggregates clipped to `[from,to)` but their `start` naming the
actual aligned interval. Totals sum additive fields, never bucket medians/rates.

**Decision effect.** Add those sentences and the exact empty-value tuple to
OpenAPI `StatsBucket`/stats response. ADR **no**. Code: retain current fill,
verify SQL and Rust alignment pre-epoch/timezone settings. Tests: unaligned
edges, exact `to`, no rows, open-only latency, model-only usage, all intervals.
Oracle: require dense output, null empty error rate/cost, clip edges explicitly.
**AC:** STA-001–STA-004, STA-009; oracle L2 bucket half.

## 23. Oracle L1 — Missing OTLP ancestors have no observed start time

**Contract.** DM §§5.5,6 requires placeholders and derived dotted orders, but an
absent OTLP parent's start timestamp is unknowable.

**Today.** `crates/orrery-core/src/trace.rs:build_trace_tree` uses the earliest
direct child's start time for a shared missing parent. Test
`missing_parents_become_placeholders` asserts a child's time on its placeholder;
`crates/orrery-storage/tests/traces.rs:otlp_children_before_their_parents_hang_under_placeholders`
checks later parent arrival. The oracle's earliest-child default agrees.

**Options / recommendation.** Null timestamp, per-child synthetic parents, or one
shared provisional timestamp. Recommend **one placeholder with earliest direct
child time**, explicitly synthetic, replaced when the real ancestor arrives.
This preserves non-null SDK dotted orders without claiming an observed start.

**Decision effect.** Add to DM §6: “A missing OTLP parent uses its earliest known
direct child's start solely for provisional ordering; arrival of more children
or the parent may change derived dotted order/depth; placeholder times are not
latency or billing observations.” ADR **no**. Code: retain algorithm; ensure
placeholder metadata is clear. Tests: reverse child arrival, differing times,
shared parent, repeated queries and eventual real parent. Oracle: freeze
`earliest_child`, never persist synthetic identity as a real event. **AC:**
MRG-025, MRG-031, CST-017.

## 24. Oracle L2 (threads) — Meaning of `last_end_time`

**Contract.** DM §7 / OpenAPI `ThreadSummary` names first/last activity and
`last_end_time`, without saying maximum known end versus the newest turn's end.
A newest open turn makes these interpretations differ.

**Today.** `crates/orrery-storage/src/ch/threads.rs:query_thread_page` uses the
summary expression `max(end_time) AS last_end_time`; `read_thread` shares the
summary path. Oracle uses maximum known turn end. Existing thread tests do not
establish this specific open-newest-turn edge as a contract.

**Options / recommendation.** Newest turn's end (possibly null), or maximum known
end. Recommend **maximum known end among the selected root turns**, null only
when none ended. It reports known history without implying thread completion;
thread liveness, if added later, must be a separate field.

**Decision effect.** Add that sentence to DM §7 / `ThreadSummary`, including the
query's selected range scope. ADR **no**. Code: retain aggregate. Tests: older
turn ending later, newest turn open, no ended turns, range clipping. Oracle:
freeze `max_known`, not `last_turn`. **AC:** THR-001, THR-002, THR-004.

## 25. D6 / IO G7 — Portable full-text token boundaries

**Contract.** DM §4.3 names `splitByNonAlpha` and Turkish-I-aware folding, without
a portable definition of non-ASCII token boundaries.

**Today.** `crates/orrery-storage/src/ch/sql.rs:search_match` calls
`hasAllTokens` on folded columns/query; `fold_column` / `fold_text` implement the
specified I replacements then `lowerUTF8`. The index migration specifies
`splitByNonAlpha`. Product delegates boundary semantics to ClickHouse; the
precise non-ASCII classification was **not independently verified here**.
`crates/orrery-storage/tests/query.rs:tokens` uses ASCII delimiters and keeps
non-ASCII characters; the integration test
`crates/orrery-storage/tests/clickhouse_schema.rs:full_text_search_is_case_insensitive_and_uses_the_index`
covers Turkish/German cases, not all Unicode punctuation boundaries.

**Options / recommendation.** Freeze the engine's tokenizer, define Unicode
word-breaking, or define simple portable classes. Recommend **ASCII letters and
digits plus every non-ASCII scalar form tokens; ASCII non-alphanumerics delimit**,
matching the IO interim model, contingent on an index-on/off corpus proving
current behavior. Preserve existing I folding, accent significance and ß≠ss;
non-ASCII punctuation remaining inside a token is intentional under this version.
Do not silently swap in Unicode word segmentation and invalidate old search.

**Decision effect.** Add that normative tokenizer and folding order to DM §4.3;
if characterization disagrees, treat adoption as a new index/tokenizer version
and migrate both indexed and unindexed predicates. ADR **yes** (search
compatibility across engines). Code: align predicate/index implementations.
Tests: underscore, ASCII punctuation, combining marks, CJK, emoji, NBSP, Turkish
and German, indexed/unindexed equality. Oracle: use explicit classes, not its
host regex `\w`. **AC:** QRY-009, THR-003, MRG-034.

## 26. Oracle O6 — Rust regex semantics versus the oracle subset

**Contract.** DM §9 already specifies Rust `regex` syntax, unanchored search,
no look-around/backreferences and a 128-KiB compiled limit. This is primarily
an oracle coverage gap, not permission to weaken an established contract.

**Today.** `crates/orrery-core/src/pricing.rs:compile_pattern` configures the
Rust regex size limit; matching uses `PriceBook::find`/`candidates`. Oracle
`pattern_matches` intentionally supports a portable subset and raises on
unsupported patterns. Python regex equivalence is not established.

**Options / recommendation.** Restrict the product to the oracle subset, use the
product matcher as its own oracle, or explicitly separate independent portable
cases from engine conformance. Recommend **retain Rust regex semantics**, publish
independent syntax/Unicode/limit vectors, and classify unsupported oracle cases
as unsupported rather than failures or skips counted as coverage.

**Decision effect.** Clarify DM §9: “Pricing regex conformance uses the documented
Rust regex dialect; an oracle's restricted subset does not narrow accepted
patterns.” ADR **no**. Code: none required. Tests: anchors, Unicode, flags,
escaping, unsupported constructs, compiled-limit boundaries; a separate engine
harness can test limits but is not an independent matching oracle. Oracle:
retain explicit unsupported outcome; extend independently where practical.
**AC:** CST-006, CST-015.

## 27. D6 / IO G3 / oracle G3 — Metadata index truncation

**Contract.** DM §4.1 says metadata values are “cut to 1 KiB” without explicitly
naming UTF-8 bytes and a valid-character cut.

**Today.** `crates/orrery-core/src/run/event.rs:metadata_index` uses
`METADATA_VALUE_MAX_BYTES = 1024` and `truncate_utf8` on raw string values or
compact JSON for other values. `metadata_index_flattens_top_level_keys` and
payload truncation tests exercise the transformation. Full `extra` is separate.

**Options / recommendation.** Bytes, Unicode scalars or UTF-16 units. Recommend
**1,024 UTF-8 bytes cut before an incomplete scalar**: the index has a predictable
storage budget while the exact value remains available in `extra`.

**Decision effect.** Replace DM §4.1 wording with that sentence and specify that
filters see the truncated index text, which need not be valid JSON. ADR **no**.
Code: retain implementation. Tests: 1,023/1,024/1,025 bytes, emoji/combining
characters, compact objects and full-extra fidelity. Oracle: freeze UTF-8-byte
policy. **AC:** MRG-033, MRG-034.

## 28. D6 / IO G8 / oracle G8 — Preview length units

**Contract.** DM §5.6 explicitly says 2,048 code points; OpenAPI preview fields
say “characters.” DM §8.1 separately specifies an 8-KiB UTF-8 offload preview.

**Today.** `crates/orrery-core/src/run/payload.rs:truncate_chars` iterates Rust
`chars`; `truncate_utf8` bounds bytes. Its truncation tests distinguish the two.
ClickHouse preview expressions use UTF-8 substring operations. This does not
mean grapheme clusters or JS UTF-16 code units.

**Options / recommendation.** Grapheme clusters, UTF-16 or Unicode scalars.
Recommend **2,048 Unicode scalar values**, keeping the explicit DM rule; a
combining sequence may be cut and emoji count as one scalar each (a joined
emoji can contain several scalars). Offload preview remains 8,192 bytes.

**Decision effect.** Replace “characters” in applicable OpenAPI preview schemas
with “Unicode scalar values (code points in valid UTF-8), not UTF-16 units or
grapheme clusters”; do not change unrelated byte limits. ADR **no**. Code: audit
all preview producers for this existing rule. Tests: astral characters, combining
marks, ZWJ sequences, JSON escapes, Rust/ClickHouse/API agreement. Oracle: freeze
codepoint policy; valid full JSON compares semantically only where byte spelling
is not contractual (D1). **AC:** EXP-013, EXP-014, MRG-013, OFF-006, LIM-016.

## 29. C3 — Required workspace header versus authenticated default scope

**Contract.** OpenAPI `info.description` says a workspace header “is required”
for callers acting in several workspaces (including local mode), while its
`WorkspaceHeader` parameter is already `required: false` and the same introduction
permits local default scope. This is a prose conflict, not a required schema flag.

**Today.** `crates/orrery-api/src/auth/mod.rs:authenticate_local` defaults to the
local workspace; `authenticate_key` takes the key's workspace and checks a
header only if supplied. `crates/orrery-api/tests/auth.rs:valid_keys_act_in_their_workspace_on_both_surfaces`
and `local_mode_acts_in_the_default_workspace_and_still_checks_keys` exercise
omitted/default scope. This is a schema inconsistency, not absent auth.

**Options / recommendation.** Make all clients send a header or make it optional
with mode-specific semantics. Recommend **optional header**, defaulting to the
key's workspace or local default; a supplied header must pass current matching
and organization checks. Keep native malformed-header 400 versus LC's 403.

**Decision effect.** Replace the contradictory workspace-scope sentence in
OpenAPI `info.description` with that defaulting rule; keep `WorkspaceHeader`
optional. ADR **no**. Code: retain auth behavior; no generated-type change needed. Tests: absent/matching/
foreign/malformed header in both modes and SDK surfaces. Oracle: distinguish
omission from an invalid supplied value. **AC:** TEN-009, TEN-011, TEN-013.

## 30. RL-015 — Traces whose root never arrives

**Contract.** Data model 5.4 says children may precede parents, forever if a
process crashed, and 6 forbids a synthetic parent. No section said what a trace
without a root is, so a per-trace view had no rule for it.

**Today.** `is_root` is `parent_run_id IS NULL`, and `root_only`, stats and threads
filter on it, so a killed agent and every live OTel agent stay out of them. The
real-model ledgers hold 83 rootless traces under `field` and 104 under
`field-linux`, and a head would read `success` in all of them while four hold an
error run.

**Options / recommendation.** Document only; redefine `is_root`; write a synthetic
root; list the placeholder; a head inside run reads; a run-level scope; or a
separate trace read. Recommend the **separate trace read**, without an `external`
state: `POST /api/v1/traces/query` returns `TraceSummary` with null outcome fields
for a rootless trace, `root_state` (`present`, `awaiting`, `absent`) and a separate
`remote_parent` that needs every top run to be remote.

**Decision effect.** New data model 5.7, amended 5.4 and 7, langsmith-compat 9 and
architecture 16.1. ADR **yes**: [0031](../adr/0031-traces-without-a-root.md). Code:
trace read, thread turns and stats counts; no migration, event, archive or mapping
change. Tests: real ClickHouse and HTTP; the oracle models the head, `root_state`,
the turn rule and the counts. A rule's default filter stays `is_root = true`.
**AC:** MRG-041, MRG-042, MRG-043, QRY-047, QRY-048, STA-011, THR-001, THR-009,
THR-010.

## 31. Decision DS-12 (2026-11-07)

`base` is the default split and an ordinary name; a given and a defaulted `base`
are one state. 'none is `base`' meant that naming none gives `base`; it was never
a ban. Basis: reads always return `dataset_split` and writes accept it, so a read's
`["base"]` must be writable; neither SDK reserves the name; experiments must select
the default split. Consequences: `/api/v1` refuses an empty
`metadata.dataset_split`, the metadata filter sees `dataset_split`, and
`PUT /datasets/{id}/splits` follows the rule in
[langsmith-compat 7.2](../contracts/langsmith-compat.md#72-examples). This is an
orrery decision, not LangSmith parity evidence.

## Decision index and review gates

| Source gap | Entry |
| --- | --- |
| D1, IO G1, oracle G1 | 5 |
| D2 | 14 |
| D3 | 1 |
| D4 | 15 |
| D5 | 2 |
| D6: IO G2/G3/G4/G5/G6/G7/G8 | 17 / 27 / 21 / 20 / 22 / 25 / 28 |
| D7 | 16 |
| D8 | 11 |
| D9 | 12 |
| D23 | 4 |
| D24 | 3 (all 16 F-DEL rows) |
| Oracle G2/G3/G8 | 17 / 27 / 28 |
| Oracle O1/O2/O3/O4/O5/O6/O7 | 18 / 6 / 19 / 9 / 7 / 26 / 8 |
| Oracle L1/L2 | 23 / 22 and 24 |
| Coverage C1/C2/C3 | 13 / 10 / 29 |
| RL-015 | 30 |
| DS-12 | 31 |
| RL-010 | 32 |

## 32. RL-010 — Personal data, attribute redaction and trace erasure

**Contract.** Data model 4.4 is new: all sent data is customer content, OTLP
ingest removes a narrow default-on key set before mapping, records keep their
request as received and list what was removed, trace deletion is a fence, a
tombstone and a background removal, and an offline scrub bounds how long
removed values and deleted traces stay on disk.

**Today.** A real exporter sent the signed-in email on every span and orrery
stored it, with no way to delete a trace or erase a workspace.

**Options / recommendation.** Contract text only; rewriting before the archive;
read-time masking; D-final as adopted, with `redacted_keys` per record, a separate
tombstone prefix, admin key roles and the offline scrub. Rejected: regex or
model PII detection, per-workspace archive encryption in V1, and the metadata
delete selector (absent from the LangSmith spec).

**Decision effect.** New data model 4.4, amended 4.1, 8.3, 8.4, 10 and 12.1,
`langsmith-compat` 8a; ADR **yes**: [0034](../adr/0034-personal-data-redaction-and-erasure.md),
amending ADR 0006. Code: ingest redaction, replay modes, the fence, trace deletion,
workspace erasure, reconcile and the scrub. OTLP mapping rules 6. Tests: real
ClickHouse, Postgres and S3-less file blob; oracle `model/redaction.py`; criteria
PRV-001 to 010; F-DEL rows 19 to 26.

Approval should identify the chosen option, exact contract amendment and any
version/migration boundary. A change to canonical bytes, sample membership,
search tokenization or identity selection needs archived-data/replay compatibility
review before rollout. Existing characterization tests remain characterization
until a decision is recorded; oracle defaults do not become requirements by
accident. Rejected alternatives are not test failures. Parallel branch changes
must be reread before implementing these proposals.
