# 0025: Select conflicting identities and render deterministic trace forests

Status: Accepted (campaign O4; shared selector also governs C2)

## Context

Broken instrumentation can repeat a run ID under conflicting immutable identities
or create parent cycles. Iterator order is not a stable selection policy, and
merging different identities can combine incompatible payloads and usage.

## Decision

Within the request's workspace and optional trace scope, prefer a normalized
start, then latest receive time, then the smallest full immutable identity in
network-byte UUID order and signed microsecond time order. Merge each identity
independently before selecting. Use the same selector for individual and batch
run reads, trace skeletons, rollup contributors and initial feedback filing.

Render a forest by cutting the displayed incoming edge of the smallest
(start_time, run_id) member of each cycle. Keep raw parent IDs and stored
LangSmith dotted orders, expose rendered parent IDs and cycle/identity-conflict
flags, and derive depth and OTLP paths from the forest. Placeholder and sibling
ordering remain deterministic. Cycle discovery and traversal must be bounded
by nodes/edges, without recursive call-stack growth.

C2 uses this selector at the first successful feedback write and preserves that
filing and creation identity across later writes, tombstones and recreation.
Its write serialization uses transaction-scoped Postgres advisory locks, up to
256 sorted stripes per workspace, held across preparation and durable writes.
Include tombstones when recovering first-write identity; ordinary reads still
hide deleted content. Preserve target/run/trace/thread, filing and creation time.
For already ambiguous historical filings, choose earliest retained creation time,
then version and full filing tuple, without rewriting old records.

Mapping version 4 adds internal resolved-row archive companions for raw
LangSmith feedback, including batched feedback. The original envelope marks
feedback as materialized so replay uses companion rows and does not re-resolve
filing against later run identities. Native resolved-row records need no extra
companion. Raw bytes remain untouched. Versions 1–3 retain historical raw replay
behavior; remapping old records is a fresh-target operation. Acknowledgement
requires every companion, original record and trace-store write; a failed request
may have partial durable effects and can be retried under the same identity.

## Consequences

No archive or existing event is rewritten. A read can choose a different winner
for previously ambiguous ties. Usage includes one selected identity per run in
a trace; stored-ancestry rollup semantics remain unchanged, including bounded
cycle traversal. A rendered edge repair is not a billing correction. Explicit
trace hints restrict selection and never broaden tenant visibility.

## Alternatives considered

Rejecting a whole trace hides useful evidence. First-row selection depends on
query plans and insert order. Combining fields from conflicting identities loses
provenance. Rewriting parent edges would erase the instrumentation defect.
