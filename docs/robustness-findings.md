# Robustness findings (2026-10-29)

Product code is unchanged in this lane. These are observations for coordinator
review, not fixes or a claim that the full campaign has passed.

## RB-PG-500-01: Postgres restart exposes HTTP 500 to ingest clients

**Contract:** RB C-PG-01 / X8 and the metadata-unavailable contract require
`POST /langsmith/runs` to return 503 with a positive `Retry-After` when Postgres
is unavailable. It must not turn an unavailable authentication dependency into
401 or 500.

**Observed in seed 1:** 500 requests produced **194 × 202, 247 × 503 and
59 × 500**. Every 500 lacked `Retry-After`. All 194 acknowledged operations
passed the full request-body archive join and public field audit; this is a
status-signalling finding, not evidence of acknowledged data loss.

The 500 responses completed in the interval **0.211 to 0.047 seconds before**
the Docker start operation returned. Their median service latency was **1.74 ms**.
This locates the failures in the restart window, rather than ordinary sustained
connection refusal. Readiness recovered in **2.279 s**, and the first successful
post-fault canary completed in **3.706 s**.

Reproduce from this branch with the isolated environment described in
[the runner instructions](../tests/robustness/README.md):

```sh
scripts/robustness.sh C-PG-01 --seed 1
```

The schedule warms single-create traffic at 5 requests/s for 5 seconds, stops
Postgres for 60 seconds, restarts it and continues traffic. The load generator
records every attempt and does not retry away errors. The first observed
violating request IDs include `lg-0000000000000001-233`,
`lg-0000000000000001-226` and `lg-0000000000000001-230`.

Evidence: `target/robustness/20261029T173924Z-22786fc5/manifest.json` and
`ledger.jsonl`, source fingerprint `2ce2be25e23a48b572acb169671c070b475515824d03d67260a478dbb4d2197a`,
recorded revision `5483237429ab142918e15b073bb19d841111633c`. The ledger records the generator parameters,
request-body BLAKE3 and response status without recording authentication keys.

**Triage hypothesis, not a confirmed cause:**
[`MetaError::from`](../crates/orrery-meta/src/error.rs) maps transport/pool errors
to `Unavailable`, but non-constraint server-reported SQL errors remain `Database`
and map to `Internal`. [`AuthError::from`](../crates/orrery-api/src/auth/mod.rs)
propagates that distinction to authentication responses. A server-side restart
error may therefore become 500; the exact SQL error still needs independent
verification. No product change has been made.

Additional seeds and the coordinator's independent reproduction are pending.
