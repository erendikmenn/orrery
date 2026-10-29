# Contract gaps and oracle policies

These choices are provisional oracle configuration, not product requirements.
The coordinator resolves gaps in contracts/ADRs before dependent campaign assertions
can count as exact behavior evidence. No production sources were consulted.

| ID | Contract section | Choice and configuration |
| --- | --- | --- |
| G1 | data-model 4.1, 8.1; langsmith-compat 2.5 | Key order, number spelling/range, negative zero and duplicate keys are unspecified. `CanonicalPolicy` defaults to sorted keys, exact arbitrary-size integers and Decimal decimal numbers, preserved decimal representation, last duplicate key wins. Set `sort_keys=False`, `numbers="normalize"`, or `duplicate_keys="reject"` explicitly. Nonfinite Python numbers are rejected; JSON `1e400` stays exact. Number/key-sensitive byte comparisons are policy evidence; use string-only cases for threshold guarantees. |
| G2 | data-model 5.1, 5.5 | `has_start` says a LangSmith create; OTLP open-span starts are ambiguous. The merge policy defaults to LangSmith-only, with an explicit all-starts option. |
| O1 | langsmith-compat 4.2; data-model 3.1 | Naive timestamps and fractional microseconds have no specified interpretation. This core requires offsets and truncates sub-microsecond timestamp fractions. Callers can normalize explicitly before supplying integer microseconds. |

The core accepts **resolved identity and normalized snapshots**. It does not yet
predict project resolution, multipart decoding, protocol attribute normalization,
duplicate-create rejection, or live transport behavior. Those belong to later B-1
models and drivers. Server-assigned values are observed from the archive; live
callers must invoke `Envelope.validate_observation` with their measured interval
and the previous block's inclusive end for the same process/node, before adoption.

| ID | Contract section | Choice and configuration |
| --- | --- | --- |
| G3 | data-model 4.1 | Metadata index truncation unit is unspecified. `metadata_index(unit="bytes")` defaults to 1,024 UTF-8 bytes cut at a character boundary; `unit="codepoints"` is available. |
| G8 | data-model 5.6 vs OpenAPI preview descriptions | `list_preview` defaults to 2,048 code points; `unit="utf16"` supports reporting the alternate interpretation. The blob preview is unambiguously 8,192 UTF-8 bytes. |
| O2 | data-model 5.3–5.5, 8.4; IO I5 | `event_count` includes duplicates, but replay is also said to change no read. `MergePolicy(event_count="rows")` counts physical rows (default); `"distinct_ids"` counts immutable event IDs. Field winners are idempotent under both policies. |
| O3 | data-model 8.1 and 4.1 | The offload rule calls every field canonical JSON, but `error` is a string. `offload(error_encoding="json")` uses quoted JSON (default); `"raw"` measures the string's UTF-8 bytes. This is not an ingest assertion until settled. |
| O4 | data-model 5.5, 6 | Cycles and multiple conflicting identities in a parent chain have no specified tree behavior. `depth` rejects cycles as a spec gap; callers must resolve conflicting identities before trace calculations. Merge itself groups by the full immutable identity. |

| ID | Contract section | Choice and configuration |
| --- | --- | --- |
| O5 | data-model 9, greedy detail pricing | Detail maps have no traversal order when counts overlap. `PricingPolicy(detail_order="sorted")` defaults to lexicographic price keys; `"insertion"` uses the supplied row order. Rounding is half-up in both modes, but the contract does not distinguish rounding each detail/base component from rounding each whole input/output part. `rounding="per_component"` defaults to rounding each amount; `"per_part"` sums exact components first. Tests with disjoint counts and exact nanodollar amounts are policy-independent. |
| O6 | data-model 9, model_pattern | Python and Rust regex engines differ. The default matcher accepts only the explicitly documented portable subset in `pattern_matches`; unsupported patterns raise instead of guessing. `choose_price` and `price_event` accept a caller-provided independently verified matcher. Compiled-size validation and the full Rust regex language are out of this core's scope. |
| O7 | data-model 9, token counts | OTLP explicitly accepts integral floats; LangSmith is silent. `langsmith_usage(integral_floats=False)` defaults to integers only and offers the alternate setting. Counts outside UInt64 are dropped; a derived total overflowing UInt64 raises a spec gap rather than silently wrapping. |

Pricing is per-event and uses supplied price-row snapshots. Cache refresh timing,
price administration, and repricing replay are not implemented by this pure core.
Rollups require already resolved unique rows per run ID and include all root-trace
contributors; non-root sums apply the documented UUID-order cap and parent limit.

## Live adapter choices (B-1 part 2)

- **L1: missing OTLP ancestor time (data-model 5.5, 6).** The contracts
  require placeholders and a derived dotted order, but do not assign a start
  time to a missing OTLP parent. The live model defaults to the earliest
  direct child's start time, shared by all siblings. `--missing-parent-time
  current_child` exposes the alternative. Neither value is learned from SQL.
- **G2 in the live runner (data-model 5.1, 5.5).** `--has-start langsmith`
  retains the core's default; `--has-start all_starts` selects the documented
  alternative. The default campaign reports the difference, not a silent pass.
- **G1 in complete previews (data-model 4.1, 5.6, 8.1).** When the whole preview
  is valid JSON, its key order and numeric spelling compare semantically, just
  like inline payloads. Truncated previews and offload bytes remain exact;
  generated threshold cases contain strings, avoiding number-spelling ambiguity.
- **Error payload representation (data-model 4.1, 8.1).** The live runner
  exposes the existing core choice with `--error-encoding json|raw`; `json`
  remains the default. The campaign's synthetic error case passes that default.

Adapter corrections found during bring-up are documented in the live findings;
none changes the independent core's merge rule. In particular, an absent
array's physical storage is `[]` with its `_set` flag zero, multipart numbering
follows main-part arrival order (LangSmith 4.4), and native run detail may retain
NULL OTLP dotted order (data-model 6 only promises derivation on trace and
LangSmith reads).

- **L2: aggregate empty/boundary choices (OpenAPI `StatsBucket`, `ThreadSummary`;
  campaign G6).** Stats buckets use UTC epoch alignment and accept either omitted
  or returned empty buckets. Empty error rates default to NULL (`stats` exposes
  `empty_error_rate`). Thread `last_end_time` defaults to the maximum known end
  over its turns; `threads(end_policy="last_turn")` exposes the other reading.
  Neither the alignment/empty-bucket rule nor the last-end choice is completely
  specified by those schemas. Exact R-7 quantiles above 8,192 values are refused,
  since the contract promises a sample there and leaves the sampling hash open.
