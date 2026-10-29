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
Matrix JSON, Markdown summary and evidence JSON retain their existing formats.
Generation is deterministic: no timestamps, absolute source paths, network,
containers or running orrery are needed. The importer reads exactly the five
named catalog files; it never reads secrets, gitignored logs or other reports.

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

No existing tests are tagged by this change. Automatic Python/Rust/JS tag
collection and JUnit adapters are a later traceability step; this CLI's input
boundary is explicit evidence JSON. With no evidence, all 408 P0 and 289 P1
criteria are uncovered. X16 dimension-pair coverage remains `null`, not zero
or an invented percentage; imported prose cannot establish executed pairs.
The report also lists criteria with exclusively `spec-as-implemented` oracles.

On reimport, unchanged signatures retain their numeric IDs. Allocation counters
prevent retired IDs being reused. Import refuses to overwrite owned/active
rows; import to a new directory and review the delta once implementation starts.
Source changes, equivalence changes, criterion links and oracle provenance
must be reviewed together. Confirmed findings should retain their minimized
reproducer and criterion/invariant/CWE references before becoming active rows;
this registry does not execute findings or treat them as verified bugs.

## Time control inventory

[time-sources.toml](time-sources.toml) records 492 temporal source anchors across
105 product files, including SQL timestamp defaults, queue leases and refill,
scheduler fresh/settle scans, experiment status thresholds, ingest deferral,
network deadlines, shutdown, and worker CPU/wall limits. Each source names its
functions, affected criteria and current test controls. `just registry` checks
the anchors against the checkout and exports them in the matrix. This is an
implementation inventory, not a new clock abstraction or a coverage claim.

Notable controls already available are `SeqClock::with_time_source`, explicit
`now` in token buckets/experiment status/signed-token verification, the worker's
injected heartbeat/report sleep, configurable component durations and isolated
DB timestamp helpers. Process wall time, PostgreSQL time, std monotonic time,
object mtimes and child CPU time remain separate. See the inventory for each
limitation; changing stored data is not equivalent to advancing a clock.
