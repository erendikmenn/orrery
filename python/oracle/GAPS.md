# Resolved contract gaps and oracle policies

The coordinator accepted these decisions in
[spec-gap-proposals.md, Decisions](../../docs/testing/spec-gap-proposals.md#decisions-2026-10-29).
RESOLVED describes the specification, not deployment or campaign coverage. Historical
policy switches remain available explicitly; defaults now select the accepted policy.
No production source or tests were consulted.

| Gap | Status / decision ID | Default and coverage |
| --- | --- | --- |
| G1 | RESOLVED — D1 / IO G1, §5 | Sorted Unicode keys, compact UTF-8, last duplicate wins; decoded numbers retain their exact wire lexeme, including negative zero, exponent spelling and arbitrarily large integers. Python-created numeric objects have only their Python spelling available. |
| G2 | RESOLVED — D6 / IO G2, §17 | Every normalized start counts, including OTLP. Historical `langsmith` policy remains explicit. |
| G3 | RESOLVED — D6 / IO G3, §27 | Metadata index: 1,024 UTF-8 bytes cut before a partial scalar. |
| G8 | RESOLVED — D6 / IO G8, §28 | List preview: 2,048 Unicode scalar values; offload preview: 8,192 UTF-8 bytes. |
| O1 | RESOLVED — oracle O1, §18 | Compatibility run timestamps accept naive UTC; truncate to the containing microsecond. Dataset timestamp parsing remains a separate surface. |
| O2 | RESOLVED — oracle O2, §6 | Physical row event counts may increase on replay; customer values and time extrema remain invariant. |
| O3 | RESOLVED — oracle O3, §19 | Error offload uses quoted JSON string bytes. |
| O4 | RESOLVED — oracle O4, §9 | Select start-bearing then most recently received identity; break each cycle at smallest `(start_time, run_id)`, retain raw parents and report cycle members. Final full-identity ties use ascending lexical order, an explicit oracle choice because the decision does not name a direction. |
| O5 | RESOLVED — oracle O5, §7 | Ascending Unicode detail keys, greedy consumption, per-component half-up rounding. |
| O6 | RESOLVED — oracle O6, §26 | Rust regex remains the product contract. The independent portable subset raises unsupported cases; these do not count as matching coverage. |
| O7 | RESOLVED — oracle O7, §8 | Both protocols accept finite integral counts in UInt64; overflowing derived totals are absent, valid parts retained. |
| L1 | RESOLVED — oracle L1, §23 | Missing OTLP parents use earliest direct child time for provisional ordering only. |
| L2 buckets | RESOLVED — D6 / IO G6, §22 | Require dense UTC epoch-aligned buckets intersecting the requested range; empty rates/costs are null. |
| L2 threads | RESOLVED — oracle L2, §24 | Maximum known end among selected root turns. |
| IO G4 | RESOLVED — D6 / IO G4, §21 | Portable bottom-8,192 SHA-256 sampling is accepted. Exact predictions above 8,192 remain explicitly unsupported here, as the decision permits until implementation. |
| IO G5 | RESOLVED — D6 / IO G5, §20 | SHA-256 of ASCII domain plus raw rule/run UUID bytes; first eight digest bytes big-endian, binary64 division by 2^64, strict comparison. |
| RL-015 | RESOLVED — ADR 0031, §30 | The head, `root_state`, `remote_parent`, trace summaries, rootless turns and rootless counts are modeled. A rule's default stays on root runs. Replay gets fresh receive times, so live checks can assert only `present` and `awaiting`; `absent` rests on the clock tests. |
| DS-12 | RESOLVED — decision DS-12, §31 | `base` is the default split and an ordinary name: the model accepts it, and duplicates drop before the count of 64. `[]` stays refused here, as `splits()` validates a named list; the LangSmith reset to `base` is left to the Rust and security tests. |
| G2-lexeme | RESOLVED — decision G2, [ADR 0036](../../docs/adr/0036-number-fidelity-by-store.md) | An OTLP double has no lexeme: in an OTLP row, numbers of `attributes`, `usage_details` and `links` compare by binary64 value, since the model spells a double as Python does. Their stored spelling is pinned by the Rust tests, and Langfuse cost text, a payload token, is compared by value here too. A reported cost keeps its source number in `usage_details`; the typed cost is the binary64 product with 10^9, rounded half away from zero. There is no model of mapping-1 (Legacy) replay: `crates/orrery-ingest/tests/numeric_replay.rs` covers replay. |
| D23 | RESOLVED — decision D23, [ADR 0033](../../docs/adr/0033-compact-terminal-jobs-by-default.md) | `JobModel` has a `compacted` state: only a terminal job past the cutoff, and past its finished runner's own cutoff, is compacted; it keeps its outcome, is 404 to read, 409 to retry, unknown to cancel and to workers, and its key never creates a job again. No live probe: compaction runs hourly with at least a day's retention and has no API trigger, so the Rust queue model (QUE-023) and retention tests check the product. |
| RL-010 | RESOLVED — decision RL-010, [ADR 0034](../../docs/adr/0034-personal-data-redaction-and-erasure.md) | `model/redaction.py` reads the shared key lists and models effective sets, a policy's limits and exact-key removal; the live model removes the default set from OTLP `attributes` and lists the keys under `redacted`. `archive.py` reads `redacted_keys`, `scrubbed_ops` and `scrubbed`. Tombstones, the fence and the scrub are covered by Rust tests, not a model. |
| IO G7 | RESOLVED — D6 / IO G7, §25 | ASCII letters/digits and all non-ASCII scalars form tokens; ASCII punctuation delimits. Search coverage remains limited to the existing live adapter. |

The other accepted decisions govern HTTP authorization, dependency deletion, job
retention, annotation/runner behavior and timing. New domain models cite those
contracts and record their actual exercised subset in their coverage report.
D9 remains a scheduled v1 parity gap after the backend campaign, not a waived feature.

Server-generated observations (timestamps, ids and leases) must be validated before
adoption. A model passing against itself is not live evidence. Accepted policies that
the server has not implemented are product divergences, never silently relaxed.
