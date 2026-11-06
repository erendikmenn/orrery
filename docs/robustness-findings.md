# Robustness findings

These are observations for coordinator review, not a claim that the full campaign
has passed. Runs took place on 2026-10-29 and, for the closing run below,
2026-11-05 and 2026-11-06. The findings' sections keep what those runs saw.

## After the product fixes

On 2026-11-06 the three scenarios with open findings ran again on `da0bf6a`, seed
1 each. They all passed, no acknowledged write was lost, and each run's
acknowledged operations passed the audit:

| Scenario | Run | 202 | 503 | 500 | No response | Slowest 503 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| C-PG-01 | `20261106T114142Z-14f2bd12` | 198 | 302 | 0 | 0 | |
| C-CH-11 | `20261106T114713Z-e19e4e33` | 212 | 213 | 0 | 0 | |
| C-S3-01 | `20261106T115013Z-9977ccd6` | 423 | 77 | 0 | 0 | 30.09 s |

- **RB-PG-500-01** is fixed in `0ec3d3b`. A failing test against the real client
  confirmed the triage hypothesis below: a restarting server's answer to the
  `SSLRequest` was a protocol error, mapped to internal.
- **RB-CH-READ-01** (F-001) was fixed in `05d13db`, after these runs' revision: a
  read has its own deadline of 3 seconds. No canary timed out in this run.
- **RB-S3-TIMEOUT-01** is fixed in `4752009`, under a 30-second bound the contract
  now names ([architecture 5.1](architecture.md#51-langsmith-sdk-ingest)).
- **RB-INFO-TRANSPORT-01** stays an unconfirmed observation. It appeared in one
  run, without an errno, and in no later probe.

Only seed 1 ran, on a host with another Compose stack up. This is no X7 or X8
acceptance, and `robustness-results.jsonl` does not hold these runs.

## Closing run

All 14 executable catalog scenarios ran on revision `637288f`, one stack at a
time: **25 valid runs and 7,643 acknowledged operations**. Every acknowledged
operation passed the archive, field and read-back audit, and every replay digest
matched. With the 2026-10-29 runs, all 14 scenarios have three seeds: 64 valid
runs, 20,317 acknowledged operations, **zero acknowledged writes lost**. Older
runs used earlier harness revisions; each row of
[the results](robustness-results.jsonl) names its revision and evidence digests.
Regenerate that file with `tools/export_robustness.py`.

| Scenario | Seed | Run | 202 | 503 | 500 | No response | First canary (s) | Result |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | --- |
| C-CH-01 | 1 | `20261105T204645Z-0e8c6d24` | 190 | 310 | 0 | 0 | 3.99 | passed |
| C-CH-02 | 1 | `20261105T204952Z-ef8eb724` | 393 | 32 | 0 | 0 | 0.84 | passed |
| C-CH-02 | 2 | `20261106T075742Z-88024d39` | 393 | 32 | 0 | 0 | 1.18 | passed, read hang |
| C-CH-02 | 3 | `20261106T074938Z-9797595b` | 393 | 32 | 0 | 0 | 0.80 | passed |
| C-CH-03 | 1 | `20261105T205343Z-cd8e9a23` | 212 | 13 | 0 | 0 | 4.94 | passed |
| C-CH-04 | 1 | `20261105T205611Z-88ec1660` | 777 | 23 | 0 | 0 | 3.96 | passed |
| C-CH-09 | 1 | `20261105T210309Z-de90e997` | 300 | 0 | 0 | 0 | 5.16 | passed |
| C-CH-10 | 1 | `20261105T210610Z-49bfeed5` | 198 | 102 | 0 | 0 | 5.16 | passed |
| C-CH-10 | 3 | `20261105T202155Z-de1f911a` | 198 | 102 | 0 | 0 | 4.83 | passed |
| C-CH-11 | 1 | `20261105T210855Z-96762ad7` | 393 | 32 | 0 | 0 | 1.32 | passed, read hang |
| C-CH-11 | 2 | `20261106T074536Z-77ffed03` | 393 | 32 | 0 | 0 | 1.20 | passed, read hang |
| C-CH-11 | 3 | `20261106T075341Z-97babb72` | 393 | 32 | 0 | 0 | 1.19 | passed, read hang |
| C-OR-03 | 1 | `20261105T211901Z-1ade7f98` | 198 | 0 | 0 | 27 | 4.93 | passed |
| C-OR-04 | 1 | `20261105T201506Z-02538916` | 190 | 7 | 0 | 28 | 3.48 | passed |
| C-OR-04 | 2 | `20261105T201737Z-fbb55584` | 141 | 7 | 0 | 77 | 3.63 | passed |
| C-OR-04 | 3 | `20261105T201946Z-d6cb19a8` | 139 | 9 | 0 | 77 | 3.52 | passed |
| C-OR-09 | 1 | `20261105T212132Z-b0403473` | 300 | 0 | 0 | 0 | 5.20 | passed |
| C-PG-01 | 1 | `20261105T202427Z-958a0f76` | 197 | 244 | 59 | 0 | 5.29 | finding |
| C-PG-01 | 2 | `20261105T202730Z-f805ef62` | 198 | 227 | 75 | 0 | 5.41 | finding |
| C-PG-01 | 3 | `20261105T203049Z-bab32efa` | 222 | 228 | 50 | 0 | 5.09 | finding |
| C-PG-02 | 1 | `20261105T211245Z-111f2262` | 292 | 58 | 0 | 0 | 0.89 | passed |
| C-S3-01 | 1 | `20261105T203419Z-d9b4e4f4` | 401 | 99 | 0 | 0 | 5.24 | passed |
| C-S3-01 | 2 | `20261105T203822Z-4db811e8` | 404 | 96 | 0 | 0 | 5.88 | passed |
| C-S3-01 | 3 | `20261105T204227Z-27b831ca` | 428 | 72 | 0 | 0 | 1.12 | passed |
| C-S3-02 | 1 | `20261105T211600Z-bfd0ab07` | 300 | 0 | 0 | 0 | 5.17 | passed |

"No response" counts refused connections while ingest was down, which C-OR-03
and C-OR-04 allow. Each took at most 1.8 ms in the closing C-OR-04 runs; none was
an in-flight request cut off. C-OR-04 completed the stop in at most 11.4 s,
inside its 25-second bound. The runner does not check the shutdown log lines
these two scenarios also specify. "Passed" means the runner's gates held; the
read hang below is a contract violation those gates do not count.

Run `20261105T212448Z-9900c2e8` (C-CH-02 seed 2) is **void**. The Mac's battery
ran out at 00:25:03 local time, five seconds after load began, and it hibernated
until 10:42:15 with ClickHouse paused. The export marks that run as having no
valid verdict, and `20261106T075742Z-88024d39` replaces it.

Other Compose stacks were running during the closing run, so its timings are
correctness observations, not performance measurements.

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
error-mapping hypothesis; raw logs were neither retained nor printed.

The closing run confirmed the finding in all three seeds, with the same repro
command. Every 500 again lacked `Retry-After`:

| Seed | Run | 202 | 503 | 500 | Canary given 500 | Acknowledged audit / replay |
| --- | --- | ---: | ---: | ---: | --- | --- |
| 1 | `20261105T202427Z-958a0f76` | 197 | 244 | 59 | `2d0e4106-0f43-52c3-8133-d54c26a585e9` | Passed / equal |
| 2 | `20261105T202730Z-f805ef62` | 198 | 227 | 75 | `74d9ad75-79c4-5a78-b2a8-e5b71f934981` | Passed / equal |
| 3 | `20261105T203049Z-bab32efa` | 222 | 228 | 50 | `1c22944c-9644-5c82-baf9-f5e71aeea2ab` | Passed / equal |

The failures cluster at one moment. These requests were sent up to 5 seconds
earlier, yet all but one completed within the last 27 ms before `docker start`
returned. `Postgres error:` markers (61, 76, 51) track the 500 counts plus the
canary, within one, and `SSLRequest` markers (62, 77, 51) match them. No
"starting up" marker appeared.

Seed 2 also shows **a second window**: request `lg-0000000000000002-24`
(run `7c6801d6-28f7-83aa-7f80-a4194ec64861`) got a 500 in 0.65 ms, 0.17 s after
the stop began, without `Retry-After`. So the mapping also fails while Postgres
shuts down, not only during restart. The runner does not audit unacknowledged
operations, so whether these 500 requests left partial state was not checked.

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

**Closing run:** it did not recur in seeds 1 to 3 (`20261105T203419Z-d9b4e4f4`,
`20261105T203822Z-4db811e8`, `20261105T204227Z-27b831ca`), which returned only
202 and 503. The margin is thin, though: each run had 32 or 33 responses slower
than 30 s, and the slowest 503 took **40.3 to 40.8 s** against the 45-second
client timeout (38.6 to 42.8 s on 2026-10-29). The failure therefore appeared in
3 of 7 runs and looks like this same tail crossing a client deadline. A client
with a timeout below about 41 s gets no retry guidance during this outage.

**Triage hypothesis, not a confirmed cause:**
[`s3_retry`](../crates/orrery-blob/src/store.rs) allows 30 s of retries, and each
attempt may wait 30 s for response headers
([`RESPONSE_TIMEOUT`](../crates/orrery-blob/src/http.rs)). Together they permit
a wait longer than either bound suggests. RB gives no numeric response bound,
so the coordinator must decide what deadline C-S3-01 should enforce.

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
The three closing runs recorded none in 300 probes.

## RB-CH-READ-01: reads hang while ClickHouse does not answer (campaign F-001)

**Contract:** X8 requires a fast contract status, 503 with `Retry-After`, when a
store cannot serve a read. The client must not be left waiting.

A canary write acknowledged just before the fault was read at once through
`GET /api/v1/runs/{id}`, and that read received **no response within its 5-second
client timeout**. The runner counts this read separately, so these runs still
report "passed".

| Scenario | Fault | Timed out | Runs |
| --- | --- | ---: | --- |
| C-CH-11 | Proxy holds the link open | 6 of 6 | `20261105T210855Z-96762ad7`, `20261106T074536Z-77ffed03`, `20261106T075341Z-97babb72`, and all three of 2026-10-29 |
| C-CH-02 | ClickHouse paused | 3 of 6 | `20261106T075742Z-88024d39`, `20261029T170043Z-f26f02ef`, `20261029T170943Z-b2cf69f6` |

In the other three C-CH-02 runs the canary's write landed in the fault and got
503, so no read overlapped it. When ClickHouse is stopped or killed instead, the
same read returns 503 in under 220 ms (C-CH-01, C-CH-03, C-CH-04, C-CH-10), so
this concerns a store that accepts a connection and then stays silent. Every
timed-out canary was readable after the fault.

```sh
scripts/robustness.sh C-CH-11 --seed 1
```

Look for the row in `canaries.jsonl` with `"write_status":202` and
`"error":"TimeoutError"`. In the first closing run that is canary
`15b3213e-fabf-592e-94fd-5b9a71cc1ede`, at 5,103 ms.

**Triage hypothesis, not a confirmed cause:** the only read deadline found is the
ClickHouse client's [`query_timeout`](../crates/orrery-storage/src/ch/mod.rs),
30 s by default plus 20%, or 36 s. In the same faults, ingest's 503 responses
took 30 to 36 s with a median of 36.0 s, which fits that limit. The canary gives
up at 5 s, so the status a patient read client would receive was not observed.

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
