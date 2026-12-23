# Campaign test registry

The campaign's derived inventory is stored as sorted JSON Lines, with exactly
one record per line and one file per family: [criteria.jsonl](criteria.jsonl),
[behaviour.jsonl](behaviour.jsonl), [conformance.jsonl](conformance.jsonl) and
[volume.jsonl](volume.jsonl). [meta.json](meta.json) stores the schema version
and ID allocation counters. [schema.md](schema.md) defines the format.
Reviewed equivalences and coordinator amendments use the same layout under
[dedup/](dedup/): `groups.jsonl`, `amendments.jsonl` and a small `meta.json`.
Neither generation nor CI needs the private reports after import. No
third-party data or new Python dependency is included.

```sh
just registry
# target/registry/matrix.json and target/registry/summary.md

uv run --directory python --locked python -m tools.registry import \
  --catalog-dir /path/to/reports/test-campaign

uv run --directory python --locked python -m tools.registry report \
  --evidence /path/to/results.json
```

`just lint` (and therefore `just check` and CI) validates the registry and
regenerates the matrix. Outputs live under ignored `target/registry/`.
`--registry` and `--dedup` name directories, defaulting to `tests/registry`
and `tests/registry/dedup`. All family files are required, including empty
ones. Each file is sorted lexicographically by record ID; duplicate IDs,
blank/multiline records and rows in the wrong family fail validation.
Changing an owner or another row field changes only that record's line.
Matrix extensions are additive; explicit execution evidence retains its format.
Generation is deterministic: no timestamps, absolute source paths, network,
containers or running orrery are needed. The importer reads exactly the five
named catalog files; it never reads secrets, gitignored logs or other reports.

## Coverage summary

`just registry` prints these counts and writes them to
`target/registry/summary.md`; `matrix.json` holds them under `named_scenarios`
and `existing_coverage.priorities`.

| Measure | Result |
| --- | --- |
| Named scenarios | 180: 170 exercised, 9 partly, 1 not exercised |
| P0 criteria with an assertion | 414 of 417: 351 both polarities, 46 positive only, 17 negative only |
| P0 criteria with none | 3: AQ-001 and RUN-001 describe a 501 for features now built; GOV-008 is a process rule |

```sh
just registry
grep -A2 '^## Named scenarios' -- target/registry/summary.md
grep '^| P0 ' target/registry/summary.md
```

These count assertion presence and a reviewed reading, not passing runs. Of the
170 exercised scenarios, 139 rest on a static reading of test bodies, which is
an upper figure, and the rest name their tests in
[scenarios.jsonl](scenarios.jsonl). A scenario marked partly says in `missing`
what it lacks.

## Import inventory

The initial import contains 1,526 source records:

| Catalog | Included records |
| --- | ---: |
| AC | 731 criteria and 22 journeys |
| IO | 180 named scenarios and four chains |
| SC | 335 named scenarios (including CX-01..07) and seven journeys |
| SEC | 78 prose case bundles from sections 2–10 |
| RB | 26 load, six soak, 63 chaos, 11 upgrade, nine restore, 24 fuzz, 16 hypotheses, 14 excluded parity cases |

The SEC document has no stable case IDs: the importer assigns
`SEC:<section>-<ordinal>` to numbered cases and actionable bullet bundles.
It retains continuation lines, including expected outcomes; a bundle can
contain several attack variants. Targets, methods and severity bullets are
not counted as independent cases. Section 5.1 (pointer forgery) and 6.6
(budgets) are paragraph bundles. Renumbering a source section requires review.
AC family *generators* and the compatibility cross-product are not expanded
into invented cases; LIM/CMP/FAM criteria are conformance. IO invariants and
SC dimension tables are authorities for later generators, not more scenarios.

AC's `Cov` values and test-name guesses are deliberately discarded. Exact AC
references, including slash lists and ranges, are expanded. SC often supplies
only area labels; these are not guessed into criterion IDs. Such sources have
an empty `criterion_ids` array until reviewed and appear in `unmapped_sources`.
A shared row can carry several precise criteria without claiming tests for them.

## Deduplication decisions

A signature hashes a normalized semantic dimension tuple plus the sorted
oracle set. It excludes IDs, source locations, ownership and test results.
For an unclassified catalog row, the behavioral description is a conservative
semantic dimension; exact wording equivalence is automatic. Reviewed groups
replace it with a named behavior family and a common oracle set. Sources in a
group retain all original input/output requirements as mandatory variants.
Adding a source to a group does not discharge any of those requirements.

The initial 28 groups consolidate nested multipart trees, SDK batch fallback,
duplicate single creates, children before parents, offload boundaries, Unicode,
merge cases, individual store outages, crash durability, mixed load, soak,
upgrades and cross-tenant cases. Related but different faults remain separate:
for example, disk full, connection resets and store downtime require different
outputs. Conformance rows stay separate even when their criterion IDs also
link to a behavior row. Load and soak remain volume rows.

The first measured count is **1,318 distinct behavior signatures**, plus
**110 conformance** and **40 volume** rows; 14 cloud LangSmith parity rows are
excluded under coordinator amendment A.1. This is an inventory count, not a
claim of passing tests, exhaustive semantic equivalence, or X16 pair coverage.
Unreviewed paraphrases can still need equivalence groups. Area counts overlap
when one behavior spans several areas and must not be summed as a total.

The source text remains available for audit. An explicit `amendment` alongside
RB U-05, B-08 and H-10 overrides the older source wording: rolling N-1/schema-N
upgrades and automatic tombstone-driven shredding on restore are required.
The 14 cloud parity cases remain identifiable as `excluded`, never waived or
included in the distinct-behavior total. Fuzz records describe targets and
oracles, not permission to use the superseded libFuzzer proposal.

## Evidence and lifecycle

Imported rows start `planned`, `establishes` (unsettled expectations), or
`excluded`. `active` means an implementation has been assigned to `owner` and
has passing result evidence. This explicit `planned` state is a Wave 0
extension to the campaign schema: merely importing a plan cannot make CI
claim its tests pass. Active chaos rows additionally require an explicit
finite, positive `recovery_deadline_s`; vague recovery prose is not converted
to a guessed deadline.

The report accepts explicit result records as defined in [schema.md](schema.md).
It rejects unknown/unlinked criteria, unknown rows, duplicate results, invalid
signatures and active rows without a passing owner. Coverage requires passing
behavior evidence with both polarities at **every** specified Verify layer.
`E2E-PY`/`E2E-JS` satisfy generic `E2E`; otherwise layer names match exactly.
No inferred unit-to-integration or integration-to-black-box ordering is used.
P0 merge/ingest/read criteria using REF additionally require an independent
model, spec, SDK, calculation or external oracle. Conformance, volume,
skipped/xfail results and `establishes` rows never satisfy acceptance coverage.

No existing tests are tagged or edited. The separate existing-test inventory
below measures reviewed assertion presence. JUnit/result adapters remain a
later step. Without explicit passing campaign results, the stricter acceptance
gate still lacks evidence for all 417 P0 and 306 P1 criteria. X16 dimension-pair coverage remains `null`, not zero
or an invented percentage; imported prose cannot establish executed pairs.
The report also lists criteria with exclusively `spec-as-implemented` oracles.

On reimport, unchanged signatures retain their numeric IDs. Allocation counters
prevent retired IDs being reused. Import refuses to overwrite owned/active
rows; import to a new directory and review the delta once implementation starts.
Source changes, equivalence changes, criterion links and oracle provenance
must be reviewed together. Confirmed findings should retain their minimized
reproducer and criterion/invariant/CWE references before becoming active rows;
this registry does not execute findings or treat them as verified bugs.

## Parameterized families

[families/](families/) holds one TOML file per family whose rows come from a
contract table. [f-del.toml](families/f-del.toml) lists the eighteen rows of
[data model 12.1](../../docs/contracts/data-model.md#121-deletion-fences-and-retained-history)
with the tests that assert each outcome, the tests that prove both orders of a
race (eleven rows) and the five tests that kill the real binary. `just registry`
fails when the contract table and the file differ, or when a named test is not in
the inventory, so the table cannot grow past its tests. CNF-0068 is owned by
`family:f-del`. Naming a test is a reviewed reading, not a passing run.

## Time control inventory

[time-sources.toml](time-sources.toml) records 492 temporal source anchors across
105 product files from the original inventory, with existing anchors refreshed
for milestone 2b and its reviewed fixes. Later clock additions still need
inventory review. The recorded sites include SQL timestamp defaults, queue leases and refill,
scheduler fresh/settle scans, experiment status thresholds, ingest deferral,
network deadlines, shutdown, and worker CPU/wall limits. Each source names its
functions, affected criteria and current test controls. `just registry` checks
the anchors against the checkout and exports them in the matrix. Decision K2 adds three
anchors in `orrery-api`'s `health.rs`: the blob-root write probe's interval and its
monotonic-clock check. Decision K3 adds eleven: the heartbeat's `renewed_at` (the lease's
anchor now includes it), the requeue backoff, the reaper's (its retry backoff anchor
moves with it into `decide`) and their cap, the age deadline and its default, and the
reaper's comparison with the Postgres start time. This is an
implementation inventory, not a new clock abstraction or a coverage claim.

Notable controls already available are `SeqClock::with_time_source`, explicit
`now` in token buckets/experiment status/signed-token verification, the worker's
injected heartbeat/report sleep, configurable component durations and isolated
DB timestamp helpers. Process wall time, PostgreSQL time, std monotonic time,
object mtimes and child CPU time remain separate. See the inventory for each
limitation; changing stored data is not equivalent to advancing a clock.

## Existing assertion coverage

[existing-tests/](existing-tests/) records **9,138** runner-discovered cases in
the root test suites: 1,698 Rust, 5,322 pytest (including 2,566 in
`python/security` and 877 in `python/reality`), 115 Node e2e and 2003 UI tests. The
body review maps 3,912 tests and retains 5,226 with empty mappings. The UI's browser
tests add 95 of the Node cases (`just ui-e2e`), unmapped: no criterion of the catalog
covers the UI. Two cases (a connection limit and the open-file limit) are compiled on
Linux only; their records say so, so discovery matches on Linux and on macOS.
See [the B-2 report](../../docs/testing/acceptance-b2.md#final-scope-and-remaining-work)
for its additions, findings, exclusions and before/after table; `just registry`
always reports the current inventory.
The secret scanner's UI display fixture classification adds three unmapped tooling
cases. The pinned CLI checks the exact fixture and neighboring values and paths in
the working tree and deleted history; no whole file, commit or rule is excluded.
The Ops corrective review adds twenty-five unmapped cases: local/provider429
classification, seven primary classification cases, thirteen persistence recovery,
reconciliation, dry-run and lease controls, the readiness mutex deadline,
authenticated token metadata, signed SDK integrity and withholding corrupt bytes
across empty transport frames. Existing payload-size corruption and maximum-token
controls are strengthened. A separate registry tooling control recognizes Python
3.12 generic clock functions while preserving missing-name and stale-line guards.
One unmapped campaign-tooling boundary case checks the child build settings,
provider credential exclusion and exact preservation of allocated ports/project.
The fixes of the campaign's findings add 17 cases, retire one raw Vercel usage
case, and turn former strict expected failures into mapped regressions. The
fixes of the campaign review add 30 unmapped regressions.
The fix of the aggregates' liveness check adds six unmapped cases, and its
review five more.
RL-010 (ADR 0034) adds ten criteria, PRV-001 to 010, as BHV-1365 to 1374, with
their cases mapped, and F-DEL rows 19 to 26; BHV-0126 and BHV-0313 now name the
reconcile (PRV-007), and the AC:FAM-006 amendment counts the longer table.
The accepted campaign decisions add 75 cases; those with no exact criterion
stay unmapped with a review note naming their decision. The guards of the
CrewAI exclusion add 104 more on the same terms, and their review adds 54.
LAB-3 adds one Rust case and 74 pytest cases on the same terms, and its review
adds five more.
The RL-015 review adds 22 cases; three are strict expected failures (`should_panic`)
of open items in the data model, and stay unmapped until those are decided.
DS-12 adds five cases, four mapped to DST-014 and one unmapped oracle model case,
and turns its strict expected failure into a mapped regression.
G2 (ADR 0036) adds 21 cases and three criteria with their rows, MRG-044 to 046
as BHV-1362 to 1364; OTLP-037 names the source cost, and amendments correct
BHV-0534 (data model 4.1 states the key order) and BHV-1120. Cases of the
three stores and the OTLP cost map to those criteria, and the JS case to
MRG-039; its registry, gate, wiring, pin and oracle model cases stay unmapped.
The merge of the decisions branch moves the real-traffic criterion that had taken
MRG-041 to MRG-047 and its row to BHV-1375, since both sides had allocated those ids.
The robustness catalog, archive-audit, baseline-comparison and results-export
harness adds 39 unmapped unit cases; these make no product acceptance coverage
claim.
The mutation tooling adds 25 unmapped unit cases, under the same terms.
The survivors of the `time-ids` mutation group add 8 more, and the placeholder
fix they led to adds one case mapped to MRG-031.
The survivors of the `pricing` mutation group add 22 more.
The `auth` mutation group adds 22 more.
The `crypto` mutation group adds 4 more: two mapped to BYK-017, one to BYK-021,
one unmapped.
The `egress` mutation group adds 5 more: one mapped to BYK-010, two to BYK-009,
one to LLM-012, one unmapped.
The `merge` mutation group adds 4 more: one mapped to OFF-002, three unmapped.
The `queue` mutation group adds 12 more, unmapped.
The `decoders` mutation group adds 46 more.
The `filters` mutation group adds 22 more.
The `scheduler` mutation group adds 20 more.
The `python-worker` mutation group adds 522 more, unmapped.
The `workspace` mutation group adds 57 more, unmapped.
The lab adds twenty usage/cap/gateway cases, twelve reconciliation/egress cases,
twelve token-audit/configuration cases, nineteen block-observer cases and six
scoped-license cases. D16 adds eleven provider-policy cases and removes the
obsolete OpenRouter-only key-presence case. Pricing clause links removed from
the migrated wrapped-call test are still exercised elsewhere.
D24 (ADR 0035) adds 68 cases. The 52 that [f-del.toml](families/f-del.toml) names
have a clause link to FAM-006; its unit, oracle model and registry tool cases
stay unmapped.
The review of D24 adds 14 cases, with the same clause link for those
[f-del.toml](families/f-del.toml) names; the one known gap it states stays
unmapped.
D23 (ADR 0033) adds five compactor cases mapped to QUE-026: a locked row that
no longer ends a run, a receipt repaired from its job row, the worker loop's one
compactor at a time with its run report, an experiment's failures kept a full
retention period after it ends, and a rule's counts, usage and backfill after
compaction. It extends one runner case, adds a compact operation to the seeded
queue model (QUE-023, now also linked to QUE-026), and adds one unmapped plan
case, the stats reads scanning the covering receipt indexes alone, and two
unmapped oracle model cases of the compacted state.
QUE-026 now states ADR 0033's contract and its two load gates (S-06 at 1-day
retention and a seeded 30M-job horizon), with the default's flip gated; amendments
restate BHV-0777, BHV-0855 (H-04) and VOL-0024 (S-06) for D23 without changing
their signatures.
The review of D23 adds four cases mapped to QUE-026: a job that can never be
compacted no longer holds back the jobs ordered after it, each run's metrics,
where only an `ok` run reports success, the runner rule at the exact cutoff,
in the candidate query and in the recheck under the runner lock, and one
compactor leader across processes, which keeps the lock between its runs. It
also adds one unmapped case: a refused queue call releases the job row it
locked before it returns. The worker loop's case also
checks that a process without the compactor lock reports a backlog of 0, and
that stopping the loops releases the lock.
RL-015 (ADR 0031) adds 49 cases, seven of them the new operation's in
`python/security`, and eight criteria with their rows, BHV-1353 to
1360, plus BHV-1361, a negative row under EVL-016; THR-001 and BHV-1041 now name
rootless turns. Cases of real stores and the SDK map to those criteria; its unit,
oracle model and cursor cases stay unmapped.
The QY-01 residue decision adds two filter-decoding cases, one mapped to QRY-003
and one unmapped, and turns its strict expected failure into a mapped regression.
The G4 decision (quantiles rounded to 1 µs, data-model 13) adds three cases mapped
to STA-003 and EXP-009, and turns its strict expected failure into a mapped regression.
The idle keep-alive decision adds four unmapped connection cases, three Rust and
one in `python/security`.
The decision review adds one filter-decoding case mapped to QRY-003: an integer past
`u64` is a number to its field, as it was before filters decoded from text.
It also adds one mapped to QRY-003: a key repeated in a filter is refused.
It also adds one experiment latency case, mapped to EXP-009: a p50 rounded to 1 µs.
The B-3 follow-up adds 55 Rust boundary cases without inferring acceptance
coverage from their names; their registry clause mappings remain pending.
The fixes of what the fuzz targets found add 24 unmapped Rust cases. The
targets themselves live in `fuzz/`, outside this inventory.
RL-003 (ADR 0037) adds three criteria with their rows, OTLP-050, OTLP-051 and
CST-028 as BHV-1376 to 1378, and amends OTLP-027 for rules 6 to 8 of data-model
4.2. It adds 13 Rust cases: twelve of the producer profiles, mapped to OTLP-050
and OTLP-051, two of them the pydantic-ai 1.0 and ADK wrappers built from source,
not captured; and one unmapped case, the run-type classifier that leaves a span
no rule types to its producer. Two integration cases against real stores, a
rollup, thread and price case and a replay of rules 6, map to OTLP-050, OTLP-051
and CST-028. Its counter of unmapped usage adds OTLP-052 as BHV-1379, with one
unit and one integration case mapped to it. The live oracle reads OTLP rules 7, and the
real-traffic package's unmapped case of an unread OTLP version moves from 7 to 6 and 8.
The RL-003 review adds two Rust cases: a guard that the native fixtures hold no
provider-minted id, unmapped, and one mapped to OTLP-051, in which a standard
first-token source wins over `ttft_ms`; and 20 unmapped real-traffic cases:
two in which a native prompt on the wire counts Claude Code's cache tokens,
four in which a run-type or token-rollup difference on OTLP is a failure, not
an oracle gap, three in which a span's instrumentation scope survives the
narrowing to the oracle, and eleven more of the RL-003 finding rule, whose one
case becomes four: only a native difference with no real model run is RL-003.
Narrowing a real span to the names a rule of data-model reads adds two unmapped
real-traffic cases: names no rule reads are dropped and counted, and the OTel
adapter's spans reach the oracle without a refusal. One existing case, which lists
the attributes narrowing removes by value kind, now sends names a rule reads, since
the names it sent are dropped before their kind is asked; its assertions name the
new keys and are otherwise unchanged. Two more unmapped real-traffic cases name the
real cases a corpus proof takes: those a finished campaign's index names, and every
one a replay holds that was never finished. Eleven more unmapped real-traffic cases
hold the GenAI fields the live oracle now models on OTLP (model, provider, payloads
and what follows them, `extra`, metadata and thread) to a failure, not an oracle gap.
The existing case in which thread membership is a gap where `thread_id` is one now
names its own gap table, since the OTLP table no longer lists `thread_id`; its
assertions are unchanged.
The fix of the live oracle's P4 (OTLP mapping rules 8: a first-chunk delay is the
decimal it spells) adds two Rust unit cases, one mapped to OTLP-035 and the `ttft_ms`
one unmapped; two integration cases now expect rules 8 in the archive envelope and
replay at the current rules, with their assertions otherwise unchanged. The same fix
turns RL-002's strict expected failure in `python/reality` into a passing regression.
The live oracle then reads OTLP rules 8: the real-traffic case of a reviewed version
moves from 7 to 8 and the unread one from 8 to 7, and three real-traffic cases deliver at
rules 8 with their assertions otherwise unchanged.
The fix of P3 (OTLP mapping rules 9: an AI SDK embedding's `ai.usage.tokens` ranks after
the other input counts) adds one Rust unit case mapped to OTLP-037, and the two
integration cases expect rules 9.
The live oracle then reads OTLP rules 9: the real-traffic case of a reviewed version
moves from 8 to 9 and the unread one from 7 to 8, and three real-traffic cases deliver at
rules 9 with their assertions otherwise unchanged.
Scanning rules concurrently in a scheduler tick adds one integration case mapped to
EVL-019: a held rule of one workspace no longer keeps another workspace's rule waiting.
The experiment read-order fix gets its regression: one unmapped integration case in
which the last evaluation completes while a request waits for the runner table, and no
experiment read, list or comparison answers `finished` without its feedback.
Replay's name history (migration 0038) adds two unmapped integration cases: a name
resolves to the project that had it at the time, and a replay puts a run sent under a
renamed project's old name back into that project; the fresh-database migration case now
names the new table. Its rename trigger adds two time source anchors (`now()` when a name
is taken away and the new one given).
The compat lane's upgrade fix adds three Postgres cases: a database that records the
rule-tie migration under its number before the renumbering upgrades to the fresh
schema (CFG-011, CFG-012), other SQL under that number is still refused (CFG-011),
and concurrent upgrades record each version once (CFG-011).
Its first-start fix adds one: processes that migrate empty stores together record
each ClickHouse and Postgres migration once (CFG-019, CFG-011).
The review of that fix adds three: the schema lock and startup migration give up
within the Postgres deadline when Postgres does not answer (CFG-009, two cases),
and a second migrator waits for a held lock past that deadline (CFG-019).
Its upgrade and restore drills (`scripts/drills.sh`) add nine unmapped unit cases of
their comparison rules and guards, and the compat matrix (`scripts/compat.sh`) one of
its cell expansion and xfail rules; their runs are evidence, not cases, and the
compat suites under `python/compat` and `js/compat` run in each cell's own install.
The merge of the compat lane after migration 0038 changes two `orrery-meta` unit cases'
records only: they keep the compat side's lines and take the merged file's hash, whose
embedded-order case lists 38; their assertions are unchanged.
The chaos lane's Rust third-opinion merge adds one unmapped harness case, and its
failpoints three unmapped Rust cases (the name list and the release marker), its
test clock two (the offset parse and the release default); its
scenario harness adds eight unmapped pytest cases. The fix of its C-CH-05 finding
adds one unmapped Rust regression (a full ClickHouse disk is unavailable), and the
fix of its C-CLK-06 finding one unmapped integration case (rule cursors start at the
process clock), and that of its C-NET-04 finding one unmapped Rust case (the
open-file limit) and, from its review, one unmapped integration case (the binary
raises a low open-file limit as it starts). The fix of its C-CH-04 finding adds one unmapped Rust regression
(a query a stopping ClickHouse cancels is unavailable).
The merge of the chaos lane after the compat lane changes twelve Rust unit cases'
records only: eleven in `orrery-server`'s `lib.rs` and one in `orrery-eval`'s scheduler,
whose files both lanes changed, take the merged file's lines and hash; their assertions
are unchanged.
The integration case of the binary's open-file limit now points both stores at its one
silent listener, since the merged startup takes the Postgres schema lock before it reaches
ClickHouse; its assertions check the same limits, and two messages say a store, not
ClickHouse.
The red-team rounds of the security workflow add two unmapped Rust cases for
RT-01 (CWE-522): a credential's base URL moved to another origin needs its secret
again, as an origin comparison and against real stores and two local providers.
RT-02 (CWE-863) adds two Rust cases: a job key's multipart request is refused at
its first attachment part, before the blob store holds a byte of it, as a reader
case (unmapped) and against real stores (mapped to WRK-009).
The red-team rounds also add the UI's stored-XSS corpus (X21, CWE-79), one Node case
of `just ui-e2e`: payloads stored as trace, feedback, dataset, judge and setting content
stay inert on every screen that shows them.
Their fixes of the code evaluator and its results add 15 pytest cases in `python/worker`:
RT-03 (CWE-674) four, a judge's answer or a sandbox result nested past the parser's
depth, two mapped to EVL-012 and two to WRK-024; RT-04 (CWE-681) three, a judge number
or a score too large for a float, mapped to EVL-012 and EVL-011; RT-05 (CWE-20) six, a
judge string or a result that cannot travel as JSON, mapped to EVL-012 and EVL-011, and
one unmapped case in which an evaluator error carries no lone surrogate; RT-06
(CWE-526) one, no process outside the evaluator lends it its environment, and RT-07
(CWE-770) one, a fork burst stops at the task limit, both mapped to WRK-024.
Decision K1 (chaos C-S3-04, a corrupt blob answers 502 `blob_corrupt`) adds five
unmapped Rust cases: the code's status, the blob error's code, a checked attachment
read that refuses another size and never ends a wrong value, and two against real
stores (a corrupt offloaded payload on both read surfaces, a corrupt attachment).
Its archive half adds one more against real stores: a replay counts a segment with a
flipped bit as failed and replays the others.
Decision K2 (chaos C-S3-08, `/readyz` of the writing roles probes the blob root) adds
three unmapped Rust cases: the probe write on a read-only root, and against real
stores a read-only root that makes a writing role unready until it is writable again
and twenty polls inside the interval that write the probe once.
Decision K5 (ADR 0038, versioned page cursors) adds five unmapped Rust cases: the new
code's status, cursor kinds split into list and version, a newer metadata cursor and a
newer dataset version cursor refused as such, and against real stores a newer runs and
projects cursor answered 400 `cursor_version_unsupported`. Two existing cursor cases
change: a run cursor of a later version of its list is now that refusal, not an invalid
cursor, and the metadata list's foreign cursors name another list instead of `m2`.
Decision K3 (ADR 0039, attempts consumed only by a job's own failures) adds 13 unmapped
cases: four Rust cases of the queue against real stores (orrery-side endings consume no
attempt while the lease epoch keeps fencing, the job's own failures still exhaust its
attempts, the age deadline ends the requeues, an expiry under a Postgres restart is
requeued uncharged) and one of the worker API (the `cause` field); seven pytest cases
in `python/worker` (the cause reported and sent, 429 and 503 and silence as orrery
unavailable, the last attempt counted in consumed attempts and never ended by orrery's
unavailability, the consumed attempts read with a fallback); and one UI case, the jobs
table showing consumed attempts. Three parameter cases of `python/worker` are renamed,
their expected error now `OrreryUnavailableError`, with bodies unchanged, and the queue's
lease unit case builds its lock with the two new fields.
Decision K9 (C-OR-02's proxy failpoint) adds two unmapped Rust cases against real
stores: a first LLM call that never settles leaves its reservation with the lease, whose
end returns it, and a settled one takes it from the lease once. Its follow-up adds one
more: a call made while the first is still open reserves anew (`lease_call_open`,
migration 0040), and two existing queue cases now settle the call, or expect the
reservation still the lease's, before the lease ends.
The fix of the feedback lock pool's self-deadlock that C-PG-03 found under decision K3 adds
two unmapped Rust cases against real stores: with one lock connection every feedback write
path answers, and sixteen concurrent creates over two lock connections all succeed.
Its eleventh failpoint adds one unmapped Rust unit case: the eleven points of RB H5 have
distinct names, each armed by its own name only.
The network isolation of code evaluators (decision K8, ADR 0043) adds 38 pytest
cases: 34 in `python/worker`'s `test_sandbox_network.py` (16 ways out of the network,
each refused with EACCES; what stays open; the weaker sandbox; a child that cannot
isolate the network runs nothing, mapped to WRK-024; refusal, policy, start-up probe
and log; the setting, mapped to WRK-025), three in `test_evaluate_run.py` (the sandbox
state in the evaluator run's metadata and a refusal as an error preview, mapped to
EVL-012 and EVL-013) and one end-to-end case against the supervised worker; the rest
are unmapped, since no criterion covers network isolation. Its review adds one
unmapped case: under a simulated kernel without the isolation, the sandbox's other
tests run the weaker sandbox and pass. The empty network namespace that closes UDP
replaces the case of UDP staying open with thirteen unmapped cases: UDP refused in the
namespace, no capability held in it, UDP open where the host refuses it, a child that
cannot enter it, the policy (six), the start-up probe and its log (two); the end-to-end
case checks UDP too. One more unmapped case bounds a fork burst inside the namespace
whatever its user's other processes do.
The independent socketpair review adds 35 unmapped cases: 24 external Unix
datagram routes (CWE-653; including Linux's raw-socket alias, flags and protocol variants,
with and without the empty network namespace), eight connected stream/seqpacket
compatibility controls, a duplex multiprocessing pipe, and two refused socket
families. Existing network-isolation assertions retain their scope.
The PRV-004 replay-redaction oracle retains in-place idempotence and also
reads original and altered-envelope variants in separate empty ClickHouse
targets with the same metadata/blob context. Their archived event clocks
stay unchanged; removed and retained identity keys are checked directly.
No criterion mapping or discovered test identity is added.
The OFF-010 strace observer recognizes rename/link and their at variants
on Linux ABIs. Its five raw-call ordering controls replace one unmapped
case, a net four unmapped cases; native durability assertions retain
their scope and do not claim a power-cut test.
The red-team lane (`scripts/security.sh redteam`, `python/security/redteam`) is a
driver, not a runner-discovered suite: its modules hold no `test_*` cases, and its
rounds' evidence lives outside the repository. Its review adds three unmapped cases in
`python/security/test_redteam_rounds.py`: only a round whose selected surfaces all
completed is dry, so a crashed round's `summary.json` never reads as a pass.
Four more unmapped cases guard its worker-token revocation probe: read the
CLI's `items` envelope, identify and revoke the newly created token, check
its heartbeat, and fail setup when that token is missing or ambiguous.
Its OTLP storage-oracle review adds 23 unmapped cases: HTTP JSON and gRPC
read back the emitted span's mapped run id in every fixture workspace and
the local default; the gzip and accepted-gRPC positive controls require
their stored runs, and unavailable observations cannot prove absence.
Seven more unmapped cases require the price-isolation owner's expected USD 2
positive control, including its bounded cache refresh, missing/wrong/unavailable
prices and the two victim workspaces.
The complete-round log review adds seven unmapped cases: initialization,
between-scan and shutdown errors, failed cleanup/observation/evidence copying,
and a server lost after the last surface all prevent a dry verdict.
Six listener-lifecycle cases are also unmapped: synchronous bind failures,
working provider/canary controls and released ports, a failed canary observer,
and incomplete summaries on listener startup or finalization failure. These
unit controls use separate ephemeral ports on standard loopback; the real
round retains its distinct, disallowed canary host.
The namespace diagnostic review replaces one host-specific errno assertion
with two controlled EINVAL/EPERM cases and adds a real-kernel refusal check,
a net two unmapped cases. The real child still must fail closed before its
source runs and report the refusal observed in a fresh interpreter.
Existing criterion mappings retain their scope.
The store lane's K7 (ADR 0042, parallel and batched archive replay) adds two unmapped
Rust integration cases: a replay into an empty database batches its writes, looks up
no run it did not write and stores what a replay one record at a time stores, and an
in-place replay still finds a stored run's create. One `orrery-server` unit case gains
the `--parallel` flag; the other changed files' records take their new lines and hash
with their assertions unchanged.
The store lane's K4 (ADR 0040, heavy reads yield to ingest) adds two unmapped Rust cases:
the share of a server's cores heavy reads take, and a heavy read past the queue refused
at once. The default-budget case also pins the queue, threads and priority defaults.
The store lane's K6 (ADR 0041, runs whose parent never arrived) adds five unmapped
cases: a root-only listing of settled orphans until their parent arrives and a default
rule reaching a killed agent's run once its trace settles (Rust, real stores), the
runs-table marker and the trace-tree note (UI unit), and both in a browser (Node). Two
existing integration cases follow the decision: the rootless trace's child is now
listed by `root_only` with `parent_missing` until its root lands, and the scheduler's
case that leaves a child out gives that child a stored parent.
The `python/security` suite is registered per parameter case: its test
functions were read, their polarity follows each case's branch, and links stay
clause-level. Most of those cases skip outside `just security`, so a record
proves presence only. The record does not seal what lies outside the test file:
case lists derive from `api/openapi.yaml`, `docs/contracts/langsmith-compat.md`
and `security/judge_injection/`, and assertions also live in `stack.py`,
`contracts.py` and `conftest.py`. A contract edit therefore changes case IDs
without changing a digest. `report` cannot see that; only `verify-discovery`
below does. `scripts/merge-gate.sh` runs it on every merge result; it is not part
of `just check` or CI, so between merges rerun discovery after a contract edit.
The milestone 2b review fixes add 37 cases; 33 have assertion-level mappings,
and two existing annotation tests gain mappings for their new assertions.
Four new tests remain unmapped: credential snapshot consistency, zero core-dump
limits, settlement lock order, and revocation of delegated job keys with their
issuer. The current catalog has no exact criterion for these behaviors. The earlier
milestone 2b, harness tooling and oracle additions retain their prior discovery
and mapping status. The independent Rust harness is checked separately by
`just check` and is outside this root-workspace inventory. Nested package tests,
including `oracle/tests/unit` and `reality/tests`, are included; the separately
locked oracle live runner has its own test suite outside this inventory. The
real-traffic package's cases are recorded with empty mappings, and the counts
above include them. Each link has its
actual layer, polarity, source anchor and an explicit inferred-confidence
note. Shared SDK assertion helpers were read; parameterized template cases
retain their individual successful/error branches. Source-file hashes and a
runner identity audit make later changes require review.

| Priority | Total | Has positive | Has negative | Positive only | Negative only | Both | None |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| P0 | 417 | 397 | 368 | 46 | 17 | 351 | 3 |
| P1 | 306 | 199 | 114 | 109 | 24 | 90 | 83 |

These are assertion-presence counts at the reviewed revision, **not execution
results or proof of every clause**. `just registry` regenerates them from the
data and lists all P0 criteria with neither polarity, grouped by area. The
matrix also gives each criterion's exact tests and layers. New e2e bodies are
discovered and reviewed, not executed during integration. No plan row is
activated and no pass result is invented. A lower-level unit assertion can
support a clause while the required integration or black-box verification is
still missing. This deliberately preserves the campaign's stronger gate.

To repeat discovery without contacting a product server or provider, from the
repository root (both cargo output streams must reach the file):

```sh
cargo test --workspace --locked -- --list > target/registry-cargo-list.txt 2>&1
uv run --directory python --locked pytest --collect-only -q \
  -o addopts='--import-mode=importlib --strict-markers' > target/registry-pytest-list.txt 2>&1
node --disable-warning=LANGSMITH_DEPRECATED_READ_RUN --test --test-name-pattern='^$' \
  --test-reporter=tap js/e2e/tests/*.test.mjs > target/registry-node-list.txt 2>&1
pnpm --dir ui exec vitest list --json > target/registry-vitest-list.json
uv run --directory python --locked python -m tools.registry verify-discovery \
  --cargo-list ../target/registry-cargo-list.txt \
  --pytest-list ../target/registry-pytest-list.txt \
  --node-list ../target/registry-node-list.txt \
  --vitest-list ../target/registry-vitest-list.json
```

All four commands enumerate tests; Node's unmatched pattern skips its bodies.
Discovery does not exercise ignored Rust integration tests or run e2e calls.
For an update, run discovery, read changed/new assertions and their helpers,
edit only the relevant JSON Lines records and metadata counts, then run the
audit and `just registry`. Do not bulk refresh hashes without reviewing bodies,
or infer an assertion from an endpoint merely used in setup. The standard
checks exercise the CLI against this committed data and its existing tooling
suite. Additional validator mutation checks for this change were run from
ignored `target/` to honor the no-test-file-edit constraint.

The Store identity review adds one unmapped real-ClickHouse regression: a missing-parent
marker and rule eligibility cannot transfer from the selected identity to a losing
project/start row whose parent is stored. Positive selected-identity controls keep
the two refusal assertions from passing vacuously.

The Store pagination review adds eight unmapped real-ClickHouse/Postgres regressions:
501 rows at the upper timestamp across restart; mixed-stream common frontiers;
pre-limit eligibility; whole-trace receive positions; sampled-out continuation;
equal logical positions; cancelled and competing cursor commits; and the queue
limit with two streams at the largest valid page size. Existing mappings stay
unchanged; these cases do not imply general identity-conflict correctness.

The Store sizing review adds two unmapped unit regressions using the actual
semaphore and sizing cache: publishing waits for every held excess turn, and
cancelling a pending reservation restores capacity before a retry. They use
manual future polling without clocks, network calls or database mocks.

The second Store review adds one unmapped real-ClickHouse regression for
full-identity materialization across projects with equal start/run/trace keys,
including ordinary/name and token/cost sorted root-only pages. Its positive
single-project control also checks the selected subtree usage.

The second Store review adds one unmapped real-ClickHouse regression with
two out-of-scope winner variants. A losing root in the query range cannot
hide a selected missing-parent sibling. Narrow-range positive controls and
ordinary losing-root rows establish that the broad root-only omission is real.

Two unmapped real-ClickHouse/Postgres cases cover failed pipelined writes followed by recovery and archived retries, for single and batched creates. Existing assertions and mappings are retained.

One unmapped real-ClickHouse/Postgres regression checks repeated workspace selectors through server replay, including raw physical event counts and the summary count. All prior assertions and mappings remain unchanged.

Two unmapped real-store regressions pause aggregate merges and split a parented start from a sparse end across receive windows, including scheduler cursor advancement and restart. Original assertions/mappings remain unchanged.

One unmapped real-store regression covers deferred replay cache dependencies at the exact named project/start. A separate positive control verifies stored-create precedence for initial historical feedback filing, with both identity premises checked. All prior assertions/mappings remain unchanged.

One new unmapped real-store regression verifies aggregate decoded-memory accounting and backpressure for compressed parallel replay behind a full writer; all existing test bodies and assertion mappings remain unchanged.

One unmapped real-ClickHouse regression verifies the effective thread setting of a heavy read queued across sizing publication. Existing test bodies and assertion mappings are unchanged.

Two unmapped real-ClickHouse regressions check root-only usage filtering and token/cost pagination against returned values when listed and selected identities have different parents. Missing-parent subtree controls and all old test bodies/assertion mappings remain unchanged.

The lab metric contract correction adds twenty-nine unmapped Python cases:
twenty-eight unit controls and one real-server case. They cover the exporter
namespace and byte-unit gauges, missing/truncated/incompatible telemetry, counter
resets and an actual rejected-ingest positive control. Existing assertion mappings
remain unchanged; discovery is not campaign acceptance evidence.

Two additional unmapped lab metric controls reject declared lazy alarm families with no samples; wholly absent lazy families remain valid.

Five further unmapped lab controls cover individual healthy HTTP/ingest counter decreases and disappearance despite growth in other series, plus normal increases without alarms. The existing alarm-rise fixture retains its cumulative healthy series; its assertions and mappings are unchanged.

Eight additional unmapped lab metric controls reject duplicate sample keys before dictionary insertion, including positive or invalid values hidden by a later zero.

Twenty-nine further unmapped lab controls bind validation and alarm aggregation to complete metric identities: key syntax, producer label sets, canonical duplicate detection, harmless prefix lookalikes and valid escaped label values. Existing mappings remain unchanged.
