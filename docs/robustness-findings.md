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
propagates that distinction to authentication responses. Protocol errors also
fall through to the internal-error variant. A restart handshake error may
therefore become 500; the precise protocol response still needs independent
verification. No product change has been made.

All three executed seeds reproduced the finding:

| Seed | 202 | 503 | 500 | Acknowledged audit / replay |
| --- | ---: | ---: | ---: | --- |
| 1 | 194 | 247 | 59 | Passed / equal |
| 2 | 195 | 253 | 52 | Passed / equal |
| 3 (setup retry) | 215 | 207 | 78 | Passed / equal |

Seed 2 evidence is `20261029T174437Z-b4afc849`; seed 3 is
`20261029T185003Z-5175c907`. The first seed-3 attempt
(`20261029T174956Z-4c3ef421`) timed out during bootstrap before traffic and is
excluded. Reproduce the other seeds by replacing `--seed 1` with `2` or `3`.

Seed 3 also returned 500 to canary run
`d4860a97-cfc9-54d5-99be-c4ba0305e272` in **12.47 ms**, without `Retry-After`.
Its fixed-marker log classification counted **79 `Postgres error:` and 79
`SSLRequest` occurrences**, matching 78 load-request plus one canary 500.
It found no startup/recovery SQLSTATE marker. This supports a restart-handshake
error-mapping hypothesis; raw logs were neither retained nor printed. The
coordinator's independent reproduction and a product fix remain pending.

## RB-S3-TIMEOUT-01: S3 outage exceeds the client's response deadline

**Contract:** C-S3-01 requires archive-dependent ingest to return a retryable
503 during the outage. The ingest process remains running; transport failures
are not an allowed outcome for this schedule.

**Observed in seed 1:** 500 attempts produced **421 × 202, 78 × 503 and one
client timeout**. Request `lg-0000000000000001-59` waited **45.003 s** after
being sent and received no HTTP status or retry guidance. Its full request body
BLAKE3 is `7375c68a7832a3bd5daf62e4946d7baf53743cf04a1b01384e87e146b8c54a2e`.
All 421 acknowledged operations passed the independent archive and field audit.
This is a bounded-response finding; it does not establish acknowledged loss.

```sh
scripts/robustness.sh C-S3-01 --seed 1
```

The fixture stops S3 for 60 seconds under 5 single creates/s, concurrency 32,
after a 5-second warmup. The load generator has a 45-second request timeout.
Evidence: `target/robustness/20261029T180801Z-956f4c0a/manifest.json` and
`ledger.jsonl`. Readiness recovered in **1.181 s** after restart; the first
successful post-fault canary completed in **1.502 s**. The shared host was busy,
so this observation needs an independent reproduction before attributing the
entire delay to a product retry policy. Seed 2 returned 420 × 202 and 80 × 503
to the load generator, but its independent canary `6f52c1c2-f9dc-55df-8ef6-ecd7e6a43945` timed out after
**40.002 s** (`20261029T181224Z-bbd3927f/canaries.jsonl`). Its 420 acknowledged
load operations passed the audit and replay. Original seed 3 had no ingest
timeout; the diagnostic repeat (`20261029T185413Z-e1b5f203`) returned
452 × 202, 47 × 503 and one client timeout. That repeat's archive/field audit
passed for all 452 acknowledgements. Thus the bounded-response failure occurred
in two load-generator runs and one independent canary run.

## RB-INFO-TRANSPORT-01: capability probes fail during S3 outage

**Contract:** the store-independent `/langsmith/info` capability route remains
available while S3 is stopped; this fault does not terminate ingest.

C-S3-01 seed 3 recorded **14 connection-level `OSError`s in 100 probes**, during
the outage. The original probe retained exception classes but not errno, so the
measurement cannot distinguish a local socket/resource failure from a server
connection failure. This is an **unclassified availability observation**, not
a confirmed product root cause. Subsequent probes retain numeric errno without
recording arbitrary exception text.

```sh
scripts/robustness.sh C-S3-01 --seed 3
```

Evidence: `target/robustness/20261029T181650Z-23442fd3/info.jsonl` and
`manifest.json`. The load ledger had **393 × 202 and 107 × 503**, no transport
failure; all 393 acknowledged writes passed archive/field verification. The
first failed probe timestamp was `1793297856189108` microseconds since epoch,
and the last was `1793297872325581`. The repeat with errno capture
(`20261029T185413Z-e1b5f203`) recorded no capability-probe failure. The original errors therefore remain unclassified;
they are not promoted to a confirmed product defect or erased by the repeat.

## RB-HARNESS-SWEEP-01: unattempted reads were mislabeled as lost

C-CH-04 seed 1 (`20261029T185850Z-a523e3a9`) acknowledged 774 operations.
The preliminary sweep read 688 successfully in **30.248 s**, exhausted its
30-second budget, and never attempted the final 86 sorted IDs. It nevertheless
reported those IDs as `lost_acknowledged_runs`. The subsequent complete archive
and field audit successfully read **all 774** operations.

```sh
scripts/robustness.sh C-CH-04 --seed 1
```

This is a **harness defect, not observed product data loss**. Commit `d9d2f6d`
records unattempted IDs separately and adds a regression assertion for an
expired-before-first-read budget. The complete second audit remains mandatory;
unattempted canary reads still fail because canaries lack that second audit.
The original manifest is retained unchanged. Larger sweeps on the shared host
may still produce an explicit `conservation_sweep_incomplete` measurement warning.
