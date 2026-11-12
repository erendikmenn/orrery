# Registry JSON Lines storage and logical schema, version 1

The CLI uses Python's standard library and validates these constraints in
`python/tools/registry/model.py` and `storage.py`. JSON object keys must be unique. Arrays of
strings contain unique nonempty strings. Unknown extension fields are retained;
required fields and their types are checked. IDs are case-sensitive.

## On-disk layout

`--registry` selects a directory containing exactly these required data files:

| File | Contents |
| --- | --- |
| `meta.json` | Small JSON object with `schema_version: 1` and `next_ids`; never embeds `criteria` or `rows` |
| `criteria.jsonl` | One criterion object per line, sorted by `id` |
| `behaviour.jsonl` | One `kind: "behaviour"` row per line, including excluded rows, sorted by `id` |
| `conformance.jsonl` | One `kind: "conformance"` row per line, sorted by `id` |
| `volume.jsonl` | One `kind: "volume"` row per line, sorted by `id` |

Each JSON Lines record is a complete UTF-8 JSON object on one physical line.
The writer uses compact separators, sorted object keys, unescaped non-ASCII
and a final LF after each record. Embedded newlines are JSON escapes. Empty
families use zero-byte files; missing family files are errors. Records must
have strictly increasing, nonempty string IDs (lexicographic order); duplicate
IDs, duplicate object keys, blank lines, multi-line objects and wrong-family
rows are rejected. Global signature, source-ID and criterion-link validation
runs after all families are loaded. Metadata extensions are preserved.

The loader reconstructs the same logical document below; no IDs, signatures,
criteria, result semantics or report formats change with this storage split.
An owner/tag edit rewrites only its record's line, not a multi-line object or
other family files. There is no legacy monolithic-file CLI input.

## Logical document

| Field | Type / meaning |
| --- | --- |
| `schema_version` | Integer `1` |
| `next_ids` | Object with positive integer `BHV`, `CNF`, `VOL` counters, each greater than every assigned ID of that kind |
| `criteria` | Array of criterion definitions, with unique IDs |
| `rows` | Array of registry rows, with unique IDs, signatures and source IDs |

Each criterion has `id` (`AREA-nnn`), `priority` (`P0`, `P1`, `P2`), required
`layer` and `oracle` arrays. The importer also stores `statement`, original
`verify` notation and `spec_reference`. Criterion IDs referenced by rows must
exist here. Areas are not criterion IDs.

## Row

| Field | Type / meaning |
| --- | --- |
| `id` | `BHV-nnnn`, `CNF-nnnn`, or `VOL-nnnn`, matching kind; numbers may grow beyond four digits |
| `kind` | `behaviour`, `conformance`, `volume` |
| `criterion_ids` | Array of exact criterion IDs; empty means not yet precisely mapped |
| `areas` | Nonempty array of catalog area labels; shared rows can name several |
| `layer` | Nonempty array: `U`, `I`, `PU`, `PROP`, `E2E`, `E2E-PY`, `E2E-JS`, `BB`, `CHAOS`, `LOAD`, `CLI`, `AUDIT` |
| `oracle` | Nonempty array: `SPEC`, `SCHEMA`, `REF`, `SDK`, `DB`, `ARCH`, `BLOB`, `DIFF`, `CALC`, `MODEL`, `MET`, `LOG`, `TIME` |
| `provenance` | Nonempty array: `model`, `spec-design`, `spec-as-implemented`, `sdk`, `calc`, `ref`, `unknown`, or `external:<authority>` |
| `polarity` | `positive`, `negative`, `both`, or `unspecified` (the import does not guess positive/negative assertions from prose) |
| `dimensions` | Nonempty object of nonempty string values: semantic dimensions, initially `behaviour` and `evidence_kind`; future concrete dimension tuples may add axes |
| `signature` | Lowercase SHA-256 of canonical UTF-8 JSON `{"dimensions": dimensions, "oracle": sorted(unique(oracle))}`; keys sorted, no whitespace, non-ASCII unescaped |
| `owner` | Null until assigned, otherwise a test identifier or `family:<name>` for a row a whole family file answers for; required and nonempty for `active` |
| `tier` | Nonempty array from `push`, `nightly`, `weekly`, `lab`, `chaos`, `prerelease` |
| `status` | `planned`, `active`, `establishes`, `excluded`, or `blocked:D<n>` |
| `sources` | Nonempty array of source objects; source IDs occur in exactly one row |
| `recovery_deadline_s` | Required for active rows containing an `RB:C-*` source: finite positive number, never a Boolean |

A source has `id` (catalog namespace, e.g. `AC:ING-019`, `SC:MRG-01`,
`SEC:3.1-01`), `source_file` (basename only), positive integer `line`, `section`
and `description`. Imported table records also retain `fields` excluding
`Cov`. An optional `amendment` contains the controlling `decision` and
`expected` outcome. These locations identify private source material without
committing its path or requiring it at report time.

## Deduplication configuration

`--dedup` selects a directory (default `tests/registry/dedup`) containing:

- `meta.json`: small object with `schema_version: 1`; never embeds collections.
- `groups.jsonl`: sorted by `id`, which is the semantic group key. Other fields
  are `kind`, `sources`, `criterion_ids`, `oracle`, `provenance` and `reason`.
- `amendments.jsonl`: sorted by `id`, which is the source ID (e.g. `RB:U-05`);
  the other fields are `decision` and `expected`.

Both JSON Lines files follow the same one-record-per-line rules as registry
families, and are required even when empty. The loader maps group `id` to
logical `key` (a second `key` field on disk is rejected), and amendments to a
logical source-ID-to-object mapping. This retains the importer's existing
configuration model without duplicate identifiers. A source may appear in
only one group and must exist in the import. The normalized group tuple is
`{"behaviour": key, "evidence_kind": kind}`. Oracle/provenance and criterion
links apply to the combined behavior. No fuzzy string matching silently merges
cases.

## Parameterized families

`families/*.toml` is optional. Each file has `schema_version = 1`, `family`,
`contract` (a repository path), `heading` (the exact Markdown heading above the
contract table), `kill_points` (test ids) and one `[[row]]` per numbered table
row, with `row`, `name` (exactly the table's), `tests` (nonempty) and `orders`
(the tests proving both orders of a race, possibly empty). Rows and contract
table must match one to one, and every id must be in the existing-test inventory.

## Named scenarios

`scenarios.jsonl` has one record per IO named scenario (the four `CH-*` chains
do not count), sorted by `id`. `verdict` is `exercised`, `partly` or
`not_exercised`. `basis` is `reading` when the verdict comes from reading test
bodies and `test` when `tests` names the inventory ids that exercise it, which
a `test` basis must do. `missing` says what an incomplete scenario lacks and is
empty for an exercised one. `report` fails on a scenario without a record, an
unknown id or an uninventoried test, and adds a count to the matrix and the
summary. A verdict is a reviewed reading, never an execution result.

## Result evidence

`--evidence` accepts a JSON array, one record per test/layer/polarity/row:

```json
[
  {
    "row_id": "BHV-0042",
    "test": "tests/test_ingest.py::test_roundtrip",
    "criterion_ids": ["ING-005"],
    "layer": "E2E-PY",
    "polarity": "positive",
    "oracle": "SDK",
    "provenance": "sdk",
    "result": "passed"
  }
]
```

All fields are required. The criterion list can be empty for an unmapped
behavior but otherwise must be a subset of that row's exact criteria. The
oracle must be declared on the row. Results are `passed`, `failed`, `skipped`,
`xfail`, `error`; polarity is `positive` or `negative`. Merely listing a
criterion on the registry row does not imply that every test asserts it.
Evidence is supplied by the test runner/adapter, not inferred from a test name.

## Matrix

`matrix.json` includes `schema_version`, `counts`, `counts_per_area`,
`uncovered` (`P0`/`P1` arrays), `only_as_implemented_oracle`, `unmapped_sources`,
`diversity`, and one `criteria` entry per criterion. Each entry has
`criterion_id`, `priority`, `required_layers`, linked `row_ids`, explicit
`tests`, Boolean `covered`, missing layer/polarity pairs, and
`independent_oracle_missing`. `summary.md` is a concise view of this same data.

## Time sources (Wave 0g)

`time-sources.toml` has `schema_version = 1` and `[[source]]` tables sorted
by `id` (the repository-relative source file). Each table contains:

- `id`, `file`: unique identity and repository-relative implementation file.
- `criterion_ids`: nonempty list of affected acceptance criteria. These links
  describe dependencies; they provide **no test coverage**.
- `controls`: what these clock reads, deadlines, thresholds or durations control.
- `test_control`: the existing test seam or an explicit limitation. Configuring
  a shorter duration or moving stored timestamps does not virtualize a clock.
- `sites`: increasing, unique source lines, each with `function`, `line`, and
  `code` (the exact stripped source line). Read each as `file:function:line`.
  `<module>` names constants, struct fields, macros or migration DDL outside
  an ordinary function. Multiple sites within a function remain individually
  visible. SQL strings retain the Rust function that executes them; migration
  defaults and predicates retain the migration file.

When present beside the registry, `report` validates all fields, criterion
references, source paths, function names and exact source-line anchors and
includes the inventory under `matrix.time_sources`. A moved/changed anchor
requires review rather than silently resolving to a different clock. Synthetic
registries may omit this extension. Missing files, unknown criteria, duplicated
sites and stale anchors fail the command.

The inventory covers first-party Rust product sources, SQL migrations, and the
Python worker. It includes library-owned timers where product configuration
sets their deadline, UUIDv7's implicit clock, metrics timers and caller-supplied
elapsed-time calculations. It excludes test helpers and dependency internals.
ClickHouse's partitions use explicit row times; no checked-in migration currently
has `now()` or automatic retention TTL. Stored heartbeat TTL is a future hook,
not a deployed zombie timer. OS CPU time and blob modification time are distinct
from wall and monotonic process time. Only a build with the `test-clock` feature
(`orrery_core::test_clock`, chaos scenarios) offsets `Timestamp::now()`; there is
no unified test clock otherwise, and Tokio's
`test-util` feature is not enabled. A new time source needs a reviewed entry;
anchor validation detects drift in recorded sites, not arbitrary new clock APIs.

## Existing tests and assertion evidence

`existing-tests/meta.json` has `schema_version: 1`, `reviewed_revision` (the
product/test revision), `status: "discovered-not-executed"`, and a `runners`
object. Each of `cargo`, `pytest`, `node`, `vitest` records its discovery
`command` and `count`. Commands are documentation, never executed by `report`.
Each runner has a sorted `<runner>.jsonl` file, one test case per line,
including parameterized cases, ignored integration tests, skipped-platform
cases, end-to-end tests and tests that assert no campaign criterion.

A record has these required fields:

| Field | Meaning |
| --- | --- |
| `id` | Stable runner identity: `rust:<crate>:<target>::<name>`, `pytest:<nodeid>`, or `<node|vitest>:<file>::<name>` |
| `runner`, `name` | Runner and its exact discovered name; pytest includes parameter IDs |
| `file`, `function`, `line`, `end_line` | Repository-relative definition and inclusive reviewed source range |
| `source_sha256` | SHA-256 of the entire definition file, including its local helpers |
| `assertion_lines` | Increasing source lines containing direct assertions/checks; may be empty for delegated assertions or no-panic properties |
| `helpers` | Reviewed assertion helpers in the same file, including transitive helpers |
| `layer` | Actual test layer; a test under `src` that needs databases is `I`, worker HTTP fakes are `U`, Rust proptest functions are `PROP`, SDK suites are `E2E-PY`/`E2E-JS` |
| `review` | Body-review note; an empty assertion list explicitly explains that no criterion assertion was established |
| `assertions` | Zero or more `{criterion_id, polarity, scope, confidence, note}` links |

A Rust test whose own attributes compile it for one OS only also has
`target_os`, with the value of that `cfg`. The two must agree, in both
directions. `verify-discovery` expects such a record only in lists from that
OS (`--target-os`, default this machine), and treats it as unreviewed anywhere
else; `report` counts it on every OS, so the matrix does not depend on the host.

Each assertion has a known criterion, `positive` or `negative` polarity,
`scope: "clause"`, `confidence: "inferred"` and a nonempty confidence note.
Positive means an exercised valid/normal behavior; negative means an exercised
rejection, injected failure, expired authority or adversarial input (including
safe acceptance of repaired input). A negated assertion alone does not make a
test negative. A test may have both polarities for a criterion when its body
exercises both. Parameterized tests with alternative branches are classified
per case, not by the union of every branch in the function.

These are manual inferences from **assertions and their inputs**, not from
names, AC `Cov` claims or product implementation. A link supports the clause
actually checked at that layer; it does not claim every clause of a compound
criterion. Internal helper/tooling tests without a demonstrated criterion
assertion remain explicitly unmapped. No test file or existing test tag is
changed. The review is allowed to read product code and is **not** independent
clean-room oracle evidence.

`report` validates the metadata, runner identities, family files, counts,
source paths, SHA-256, function/range anchors, helper references, layers and
links. Unknown criteria, missing notes, duplicate links or stale sources fail
before output is written. It also compares the definition-file set with the
current first-party Rust test attributes, Python `*/tests/test_*.py` and
`security/test_*.py`, Node `js/e2e/tests/*.test.mjs`, and UI `*.test`/`*.spec` TypeScript files. This
conservative check detects added/removed files under those conventions; it is
not a replacement for runner collection. New test frameworks or generated
tests require extending discovery and reviewing the resulting inventory.
Imported fixture/helper dependencies outside a definition file are not sealed
by its digest: review those changes and rerun discovery too.

`verify-discovery` compares fresh runner outputs against **all** reviewed
identities as multisets. Cargo target headers disambiguate identically named
integration tests; pytest collection must include e2e; Node uses a no-match
test name pattern and TAP subtest names (which must be globally unique in this
inventory); Vitest supplies JSON names and source paths. An added, omitted or
duplicated case fails. Raw runner outputs stay in ignored `target/`.

The additive `matrix.existing_coverage` contains every reviewed test, links per
criterion, counts by runner/layer, `priorities`, and `uncovered_p0_by_area`.
Each priority has `total`, inclusive `has_positive`/`has_negative`, and the
four mutually exclusive counts `positive_only`, `negative_only`, `both`,
`none`. Multiple tests/parameter values never inflate criterion counts.
"Uncovered P0" in this section means **no existing assertion link of either
polarity**. The separate campaign `uncovered` field retains its stronger
passing execution, both-polarity, required-layer and independent-oracle rules.
Neither discovery nor assertion presence promotes rows to active or passes
that gate. A skipped/ignored test can therefore establish *presence*, but
never a passing result.
