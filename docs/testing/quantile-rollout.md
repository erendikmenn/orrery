# Quantile sampling v1 rollout measurements

Measured on the isolated `orrery-w1` ClickHouse 26.8.36.3 container on macOS
arm64, 2026-10-29. These are local engine microbenchmarks, not a latency SLO.
Both variants aggregate latency p50/p99 and first-token p50 with four query
threads and a 512-MiB query memory limit. Inputs use `numbers_mt(n)`, UUIDs
encoded from row numbers, and full identity bytes as defined in data-model §13.
The new variant computes two domain-separated SHA-256 digests, bounded
`groupArraySorted(8192)` tuples and exact R7 over the selected values. The old
variant uses `quantilesDeterministic` / `quantileDeterministic` and cityHash64.
Values are `number % 10000`; grouped runs use `number % groups`.
Times and peak memory come from QueryFinish rows of `system.query_log` after
`SYSTEM FLUSH LOGS`, with a distinct query ID per run. Three repetitions except
for the ten-million-row check (one). Container activity can affect times.

| Rows | Groups | Previous duration ms | Portable duration ms | Previous peak bytes | Portable peak bytes |
| --- | --- | --- | --- | --- | --- |
| 160,000 | 1 | 10 / 5 / 5 | 115 / 113 / 114 | 11,156,184 | 56,190,124 |
| 1,000,000 | 1 | 16 / 15 / 14 | 206 / 201 / 201 | 20,989,170 | 133,968,274 |
| 160,000 | 16 | 11 / 11 / 10 | 262 / 253 / 253 | 11,156,168 | 125,628,708 |
| 10,000,000 | 1 | 128 | 1,520 | 20,989,186 | 128,201,058 |

The portable aggregate is more expensive. Peak memory remains bounded with
increasing row count at a fixed group count (including ten million rows), but
concurrent groups and threads add state. The existing read deadline and query
memory controls remain necessary. This measured cost is accepted for portable
sample membership; do not infer a full-service latency guarantee from it.

Independent Python hashlib/R7 fixtures are in
[quantile-sampling-v1.json](../contracts/quantile-sampling-v1.json), with their
input recipe and sample membership digests. The implementation regression checks
those memberships, 8,191/8,192/8,193 boundary quantiles, heavy tails, reversed
write parts and physical compaction. Existing project-stat and experiment
integration tests cover the consuming surfaces, including the 160,000-run
repeatability scenario. The command is:

```sh
cargo test --workspace --locked --test quantiles --test stats --test experiments -- --ignored
cargo test --workspace --locked --lib bounded_membership_matches_independent_vectors -- --ignored
```

Run these only with the isolated stack's connection environment loaded.
