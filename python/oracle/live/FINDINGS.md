# B-1 live findings

These classifications come from wire bytes, independently decoded archives,
read-only SQL and the written contracts. No product source or production test
was opened, and no product code was changed. Lower-layer discrepancies are
retained even when public reads happen to agree.

## Product divergences

### P1 — Empty OTLP attribute containers survive normalization

**Contract:** [data-model 4.1](../../../docs/contracts/data-model.md#41-fields),
`attributes`: keys whose value is empty or zero are left out.

A single otherwise ordinary OTLP span stores `"resource": {}` and `"scope": {}`
in `run_events.attributes`. The model omits both. The `kind: "unspecified"`
value is nonempty and is expected. The discrepancy first appears at **L3**,
then is inherited by the merged views. It occurs on HTTP JSON and protobuf.
Inspection of the nested JSON diffs found only those two unexpected keys.

Minimal repro: [otlp-empty-maps.json](repros/otlp-empty-maps.json), **one request**.
The explicit minimizer reduced the first failing eight-operation prefix to one.
Hypothesis strict mode independently shrank to a single OTLP JSON create.
Classification: **product/contract divergence**, not evidence of lost span data.
If those containers are intentionally mandatory, the contract needs an exception.

### P2 — Duplicate single-run POST is absent from operation counters

**Contract:** campaign IO **C5**, architecture
[15](../../../docs/architecture.md#15-self-observability), and
[LangSmith 4.6](../../../docs/contracts/langsmith-compat.md#46-post-runs-and-patch-runsrun_id).

POST a run, then resend the exact bytes. Responses are 202 and 409; two archive
records exist, and only the first request has an event row, as expected.
For the second request the expected operation delta is
`accepted=0, duplicate=1, rejected=0`; the actual delta is all zero.
Thus the sum of decoded operations and the metric sum disagree. Batched duplicate
creates do increment the duplicate series in these runs.

Minimal repro: [single-duplicate-counter.json](repros/single-duplicate-counter.json),
**two requests**. Removing either request removes the counter discrepancy.
Classification: **product observability bug** against C5; no data-loss claim.

## Contract gaps exposed by live comparisons

These are named LG1 to LG4 so they do not collide with the gaps of
[GAPS.md](../GAPS.md). They were G1 to G4 until 2026-11-07, and
[VERIFICATION.md](VERIFICATION.md) and the recorded `repros/*.json` keep those
names.

### LG1 — An open OTLP span sets `has_start`

**Contract:** [data-model 5.1, 5.5](../../../docs/contracts/data-model.md#55-derived-fields);
existing oracle gap **G2** in [GAPS.md](../GAPS.md).

A single open OTLP span produces a `start` event. Both merged views report
`has_start=1`, while the contract defines it as receipt of a **LangSmith create**.
The oracle's default LangSmith-only policy predicts false. The existing
`all_starts` alternative predicts true. This is classified as a **spec gap**
rather than a product fix request, consistent with the approved core's G2.

Minimal repro: [otlp-has-start.json](repros/otlp-has-start.json), **one request**.
`--has-start all_starts` selects the alternative explicitly. The unrelated P1
attribute-container discrepancy is still reported under either policy.

### LG2 — Numeric spelling in complete previews (resolved)

**Contract:** [data-model 4.1, 5.6](../../../docs/contracts/data-model.md#41-fields),
[ADR 0024](../../../docs/adr/0024-lossless-json-number-tokens.md) and
[ADR 0032](../../../docs/adr/0032-number-fidelity-by-store.md). Resolved: no gap
remains. The product spelled a small producer cost `1e-6` in a preview where the
model serializer spelled `0.000001`. Since payloads keep their tokens (G1 in
[GAPS.md](../GAPS.md)), the model decodes the wire with its lexemes and a complete
preview compares as canonical JSON with exact tokens; truncated previews and
offload bytes compare as bytes. Only an OTLP double, which has no lexeme, compares
by binary64 value. Not re-run live since this change.

Historical repro: [numeric-preview.json](repros/numeric-preview.json), **one request**.
Regression: `tests/test_normalize.py::test_complete_json_preview_preserves_accepted_d1_number_spelling`.

### LG3 — Missing OTLP parent's synthetic start time

**Contract:** [data-model 5.5, 6](../../../docs/contracts/data-model.md#6-dotted_order).
Placeholders are required, but their synthetic timestamp is not specified for
OTLP. Two missing-parent siblings starting one microsecond apart show the
product uses the earliest child's time for their shared placeholder. The initial
per-child interpretation disagreed on the later sibling's dotted order.
Classification: **spec gap**. The default explicit policy is `earliest_child`;
`--missing-parent-time current_child` exposes the alternative.

Minimal distinguishing repro: [missing-parent-time.json](repros/missing-parent-time.json),
**two requests**, with `--missing-parent-time current_child`.

### LG4 — The arithmetic of R7 quantiles is not stated

**Contract:** [data-model 13](../../../docs/contracts/data-model.md#13-portable-quantile-sampling-v1)
gives `value[i] + (h−i)*(value[i+1]−value[i])` with `h=(n−1)p` and no number domain.
The model reads it exactly, in decimals. ClickHouse computes it in Float64, where
0.99 has no exact form: latencies 100, 100, 100 and 600,100 ms give an exact p99 of
582100, and the product answers 582099.9999999999, in project totals and bucket
totals alike. Both follow the formula; a storage engine behind the trait could give
either. Classification: **spec gap**, not a product bug.

**Decided:** data-model 13 now states R7 on exact durations, rounded to 1 us, and lets
an engine differ from that value by at most 1 us, and only at a rounding tie or within
the binary64 error of one. The product rounds every latency and first-token quantile
it answers, and `aggregates.within_contract` compares within exactly that sentence.
Repro: [quantile-rounding.json](repros/quantile-rounding.json), **four requests**. On
a clean stack it replays with no divergence once the schema pin is current; the
committed `schema.json` is behind the branch's migrations, so `replay` stops at
`SchemaChanged` until `capture-schema` runs, which is a review of its own
([VERIFICATION.md](VERIFICATION.md)). Regression: `test_a_stats_quantile_is_the_exact_r7_value` in
`python/security/test_dataset_scenarios.py`.

## Status at mapping rules 4 and 5

P1 and P2 no longer reproduce: on 2026-11-07, at LangSmith rules 4 and OTLP rules 5,
[otlp-empty-maps.json](repros/otlp-empty-maps.json),
[single-duplicate-counter.json](repros/single-duplicate-counter.json) and the six
other plans in `repros/` replayed with no divergence under the default policies.
[VERIFICATION.md](VERIFICATION.md) has the run.

## Corrected oracle/adapter mistakes during bring-up

These are model bugs, not product findings. Their corrections were committed
before the 500-sequence run. They are retained here so pilot failures are not
misrepresented as product defects.

| Correction | Contract evidence | Small regression/repro |
| --- | --- | --- |
| Native `/v1/traces` used the LangSmith workspace header and reached the default workspace. It now uses `X-Workspace-Id`. | architecture 5.2 | `tests/test_wire.py::test_native_otlp_workspace_header_is_not_langsmith_header`; [OTLP absence](repros/otlp-absence.json) |
| Multipart indices were grouped posts-first. They must follow main-part arrival order; repeated main parts must remain distinct. This also caused false blob-key and merge failures. | LangSmith 4.4 versus 4.5 | `tests/test_wire.py::test_multipart_indexes_main_parts_and_preserves_repeated_operations`; [multipart order](repros/multipart-order.json) |
| A null array was projected as physical NULL rather than `[]` with `_set=0`. | data-model 4.1, 5.3 | `tests/test_normalize.py::test_null_array_is_unset_physical_array_and_time_clamps`; [null tags](repros/null-tags.json) |
| Native run detail was incorrectly required to derive OTLP dotted order. Only trace and LangSmith reads promise that derivation. | data-model 6; OpenAPI `RunSummary` | [OTLP absence](repros/otlp-absence.json); L6 passes |
| Absent OTLP events/links were initially predicted as provided empty arrays; unspecified kind was initially omitted. The nullable-field rule and explicit kind mapping govern these fields. | data-model 4.1 | [OTLP absence](repros/otlp-absence.json); L3 now differs only on P1 |
| Request-row collections inherited ClickHouse UUID ordering, creating false event-ID/seq pairing differences. Collections are now compared in canonical ID order. | data-model 5.3 UUID byte-order caveat | [multipart order](repros/multipart-order.json); C3/C4 passes |

## Reproduce independently

From a worktree with its lane's ports free (`ORACLE_LANE`, [README](README.md)):

```sh
cargo build -p orrery-server
uv run --project python/oracle/live orrery-oracle-live up
uv run --project python/oracle/live orrery-oracle-live replay python/oracle/live/repros/otlp-empty-maps.json --strict
uv run --project python/oracle/live orrery-oracle-live replay python/oracle/live/repros/single-duplicate-counter.json --strict
uv run --project python/oracle/live orrery-oracle-live down
```

Strict replays of known divergences intentionally exit nonzero. Discovery mode
omits `--strict`, writes the same reports and returns the grouped findings.
Every replay creates fresh workspaces and identities; it never needs the original
databases. Curated plans contain no credentials or machine-specific UUIDs.
