# Registry JSON schema, version 1

The CLI uses Python's standard library and validates these constraints in
`python/tools/registry/model.py`. JSON object keys must be unique. Arrays of
strings contain unique nonempty strings. Unknown extension fields are retained;
required fields and their types are checked. IDs are case-sensitive.

## Document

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
| `owner` | Null until assigned, otherwise a test identifier; required and nonempty for `active` |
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

`dedup.json` has `schema_version: 1`, `groups` and optional `amendments`.
Each group supplies a `key`, `kind`, `sources`, `criterion_ids`, `oracle`,
`provenance` and review `reason`. A source may appear in only one group and
must exist in the import. The normalized group tuple is
`{"behaviour": key, "evidence_kind": kind}`. Oracle/provenance and criterion
links apply to the combined behavior. No fuzzy string matching silently merges
cases. `amendments` maps known source IDs to decision/expected objects.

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
