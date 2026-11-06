# orrery-oracle

An independent, strictly typed Python reference model derived from the written
contracts. The authors did not inspect or import production Rust, worker, harness,
or existing test sources. Contract citations and import-boundary guards run with
its unit tests.

Implemented core:

- UUIDv5 event/job IDs, deterministic UUIDv7 fixtures, OTel ID conversion,
  dotted-order parsing/building, timestamp encodings and event-time rules.
- Iterative lenient-Unicode JSON decoding/canonicalization through 1,000 levels.
- Field-level merge using all five ordering components, payload-pointer pairing,
  derived fields, offload and previews, BLAKE3 payload verification.
- Versioned operation/answer ledger and independent data-model 8.4 archive reader.
- Usage extraction, Decimal pricing, historical price choice, model-only rollups.
- JSON/static HTML trace reports, L0–L15 statuses, first broken boundary,
  structured diffs, merge-winner explanations, and offline ledger reproduction.

Model functions live in `orrery_oracle.model`. Campaign consumers share the merge
through `from orrery_oracle.merge import merge`. Inputs are normalized event
snapshots and resolved identities. The model does not import a protocol decoder
from the product. See [GAPS.md](GAPS.md) for explicit policies and missing models,
and [LEDGER.md](LEDGER.md) for the shared wire format.

From the repository root:

```sh
uv sync --directory python --all-packages --locked
uv run --directory python pytest oracle/tests -q
uv run --directory python mypy oracle/src
uv run --directory python --package orrery-oracle orrery-oracle replay-log \
  oracle/examples/null-overwrite.jsonl --out ../target/oracle/demo
```

The last command intentionally exits **1**: a hand-written ledger contains a
faulty observed state where a null update erased a prior name. Its report locates
the error at **events→state**, shows `/name`, and explains the winning start event.
The output contains `report.json`, `report.html`, `merge-trace.txt`, and a copied
`oplog.jsonl`. Its reproduction command reruns the same comparison offline.
No server, containers, provider keys or network are needed. Reports escape all
input text and use no external assets or JavaScript.

This example is a report **skeleton**, not a live campaign result. The live
adapters and their measured coverage are documented separately below. The
normalized model snapshots in this demonstration are hand-authored; L0 wire bytes
are retained but their decoding into snapshots is not yet verified. Unobserved
layers stay `unchecked`, and a report with missing evidence cannot become `pass`.

## Live tracing campaign

The separately locked [live runner](live/README.md) drives real LangSmith and OTLP
HTTP ingestion, probes storage read-only, and compares it with this model. See
[coverage](live/COVERAGE.md), [findings and minimal repros](live/FINDINGS.md), and
[verification](live/VERIFICATION.md). The live package does not import production
code. Its dependencies and generated evidence stay inside `python/oracle`.

## Remaining-domain campaign

Feedback, datasets, worker queues, rules, tenancy and annotation queues have
independent model modules and live drivers. The [domain verification record](verification/README.md)
contains the 27,000-sequence results, clean-tree provenance, accepted F-007
classification, internal SQL/archive/metrics/replay samples, named edge cases
and remaining limits. These domain results belong to `campaign/oracle-2`; the
older tracing record above remains historical evidence from `campaign/oracle`.
