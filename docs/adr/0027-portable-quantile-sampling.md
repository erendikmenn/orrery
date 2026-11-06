# 0027. Portable quantile sampling

- **Status:** Accepted
- **Date:** 2026-10-29

## Context

The previous deterministic ClickHouse reservoir did not specify portable sample
membership. Repeated reads alone cannot establish cross-engine equivalence.

## Decision

Adopt `orrery/quantile-sample/v1` from [data-model §13](../contracts/data-model.md#13-portable-quantile-sampling-v1):
bottom-8,192 domain-separated SHA-256 full identities, then R7 interpolation.
Use bounded sorted aggregation, not an unbounded array of all measurements.
Benchmark time and memory before the implementation's rollout commit and verify
independent boundary vectors, partition permutations and heavy tails.

## Consequences

Above-threshold percentiles can change at rollout. Sampling is a read contract,
so historical events and archive mappings remain unchanged; all readers must
upgrade together if identical aggregates are required. Memory scales with the
number of groups and concurrent aggregate states, capped per sample at 8,192.
A sample estimate has no distribution-free accuracy guarantee.

## Alternatives considered

- Pin the ClickHouse reservoir implementation: couples future engines to hidden
  engine/version details.
- Promise only repeatability: insufficient for independent oracle predictions.
- Exact unbounded arrays: violates bounded-memory query design.
