# Live verification record — 2026-10-29

All commands ran from `/Users/mehmeterendikmen/Projects/orrery-wt/oracle` on
`campaign/oracle`. Product source was neither read nor changed. Only the specified
contracts, architecture, OpenAPI, campaign documents, the independent oracle,
and live observations informed the model. The Rust binary was built in this
worktree. [verification.json](repros/verification.json) records its product base,
run counts and generator coverage; [evidence.json](repros/evidence.json) contains
small, concrete finding diffs.

## Generated runs

| Run | Seed | Requested examples × maximum steps | Workspaces | Nonempty executions | Ingest requests | Decoded operations |
| --- | --- | --- | --- | --- | --- | --- |
| Main | 20261029 | 500 × 12 | 2 | 512 | 5,949 | 7,504 |
| Aggregates/threads | 20261030 | 50 × 6 | 2 | 52 | 279 | 344 |
| Three-workspace sweep | 20261031 | 10 × 6 | 3 | 10 | 60 | 76 |
| **Total** | | | | **574** | **6,288** | **7,924** |

Hypothesis can execute partial exploration prefixes in addition to its example
budget. “Nonempty executions” counts real executions that sent requests and ran
teardown checks; empty machine constructions are excluded. `summary.json`'s
legacy `operations` key counts HTTP ingest requests, not operations inside a
batch. Decoded-operation counts above come from the ledger's operation records.
The main run recorded 70,420 request/answer pairs including probes through HTTP,
with 2,171 exact-byte resends. All seven transports and all ten payload variants
were exercised. The aggregate supplement delivered 86 explicitly threaded actions;
the three-workspace supplement delivered 21, and exercised workspace index 2 nine
times. The final generator defaults to three workspaces.

All three runs completed normally in discovery mode and reported the same three
active finding groups: P1, P2 and G1 in [FINDINGS.md](FINDINGS.md). Discovery success
means the run completed and saved its findings, not that the product conformed.
No new findings came from aggregate/thread or third-workspace coverage.

```sh
cargo build -p orrery-server
uv run --project python/oracle/live orrery-oracle-live run --sequences 500 --steps 12 --seed 20261029 --output python/oracle/.campaign/campaign-500
uv run --project python/oracle/live orrery-oracle-live run --endpoint http://127.0.0.1:38585 --sequences 50 --steps 6 --seed 20261030 --output python/oracle/.campaign/aggregate-50
uv run --project python/oracle/live orrery-oracle-live run --sequences 10 --steps 6 --seed 20261031 --output python/oracle/.campaign/three-workspaces
```

The aggregate supplement used a second owned server on HTTP 38585/gRPC 34318,
with disjoint workspaces in the same isolated stores. Its per-process counters
could not contaminate the main server's C5 measurements. The initial main run
began before the provenance feature was added, so its reports retain
`commit: unspecified`; their ledgers were not rewritten. Supplemental runs and
final repro verification have source/contract hashes and git revisions in their
`provenance.json` files.

## Shrinking and final repro verification

```sh
uv run --project python/oracle/live python python/oracle/.campaign/minimize-findings.py
uv run --project python/oracle/live orrery-oracle-live run --endpoint http://127.0.0.1:38585 --strict --sequences 30 --steps 6 --seed 20261029 --output python/oracle/.campaign/hypothesis-shrink
uv run --project python/oracle/live python python/oracle/.campaign/verify-repros.py
```

- Explicit minimization: P1 **8 → 1** requests; G1 **11 → 1**; P2 **2 → 2**.
- Strict Hypothesis run intentionally exited **1**, reducing to one OTLP JSON
  operation after 40 nonempty executions and 90 requests.
- Final replays confirmed P1/P2/G1. The corrected multipart-order, null-tags and
  numeric-preview cases passed with no findings.
- `--has-start all_starts` removed the G1 comparison failure. The missing-parent
  alternative reproduced only the additional L7/L8 dotted-order gap, with a
  one-microsecond difference. P1 remained independently visible in OTLP cases.
- Read-only aggregate audits of completed main-run sequences passed before the
  aggregate generator supplement ran.

Retained, gitignored artifacts:

- `.campaign/campaign-500/{summary.json,sequence-*/ledger.jsonl,sequence-*/step-*.json,sequence-*/step-*.html}`
- `.campaign/{aggregate-50,three-workspaces}/` with the same artifacts and provenance
- `.campaign/verified/<repro>/sequence-0001/step-*.{json,html}` for final, small reports
- `.campaign/hypothesis-shrink.log` and `.campaign/minimization.log`

Paths above are relative to `python/oracle`. The committed plans in `live/repros`
are standalone; the temporary orchestration scripts are not needed to reproduce
a finding through the CLI commands in [FINDINGS.md](FINDINGS.md).

## Checks

Every command below passed; the last `just check` completed after the final
runtime change and before the final evidence commit.

```sh
uv run --directory python ruff check oracle
uv run --directory python ruff format --check oracle
uv run --directory python mypy --strict oracle/src
uv run --directory python pytest oracle/tests -q
uv run --project python/oracle/live ruff check python/oracle/live
uv run --project python/oracle/live ruff format --check python/oracle/live
uv run --project python/oracle/live mypy --config-file python/oracle/live/pyproject.toml python/oracle/live/src
uv run --project python/oracle/live pytest python/oracle/live/tests -q
uv build --project python/oracle/live --out-dir python/oracle/.campaign/dist
just check
```

Results: **135 core tests**, **26 live tests**, strict typing and both lint/format
checks passed. The wheel contains `py.typed`, `schema.json` and SQL probe resources.
The nested workspace is checked separately because changing root CI/workspace
configuration was outside this task's authorized paths. Additional dependency
licenses were checked from installed distribution metadata; all are permitted
(see [README.md](README.md)).

Live permission checks confirmed only SELECT grants for the ClickHouse probe
role, and Postgres `transaction_read_only=on`, SELECT=true, INSERT=false. The
fingerprint matched and the unit drift test refused a changed fingerprint.

## Cleanup and remaining limits

Both owned orrery processes were stopped. The command below removed only compose
project `orrery-oracle`, its network and its volumes; the shared `orrery` project
was never targeted. File-store archives and reports remain under ignored
`.campaign` for review.

```sh
uv run --project python/oracle/live python python/oracle/.campaign/stop-audit.py
uv run --project python/oracle/live orrery-oracle-live down
```

Product fixes and resolution of the documented spec gaps are the coordinator's
work. No claim is made for excluded lanes or invariants: see the explicit list
in [COVERAGE.md](COVERAGE.md), including authenticated tenancy, gRPC/S3, replay,
faults/backpressure, deferred identity windows, pricing-table changes, full OTLP
mapping families, large/deep traces and other campaign machines. Native response
fields shared with the model are compared; exhaustive OpenAPI-schema validation
and the full random filter grammar remain follow-up work.

# Live verification record — 2026-11-07

On `campaign/fixes` at 6b4156e, lane 7, with the binary built in that worktree and
the reviewed rules of the [README](README.md#reviewed-mapping-rules). Before them, a
five-sequence run stopped all 70 steps at L2 (`/mapping_rules`, expected 1, observed
5), with L3 and everything after unchecked.

| Run | Seed | Requested | Completed sequences | Ingest requests | Operations | Exact resends |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| Main | 20261029 | 500 × 12 | 507 | 5,593 | 6,964 | 1,930 |

All seven transports and all ten payload variants ran. L0 to L9 and L13 passed all
168,132 of their observations. L10 passed 65,206 and failed 96, all one group, G4 in
[FINDINGS.md](FINDINGS.md): `/latency_p99_ms` in project totals and in bucket totals,
48 failures each, on 24 steps.

This run moved the model to the current rules; it did not compare what they added. No
generator sends an `ai.*` attribute, so no rules 5 mapping was compared here. The
lockstep sends no feedback, so rules 4 was left to the audits below.

At ab9f11f, on a clean tree, all six domain machines passed 12 of 12 sequences at
seed 11 (5,298 requests, 10,130 checks) and all six audits passed 3 of 3 samples at
seeds 11 to 13, archive, SQL rows, metrics and replay included. The domain machines
alone do not check those layers; the audits do.

```sh
export ORACLE_LANE=7
uv run --project python/oracle/live orrery-oracle-live up
uv run --project python/oracle/live orrery-oracle-live run --sequences 500 --steps 12 --seed 20261029
uv run --project python/oracle/live orrery-oracle-live replay python/oracle/live/repros/quantile-rounding.json --strict
uv run --project python/oracle/live python -m orrery_oracle_live.domains.runner feedback --sequences 12 --steps 8 --seed 11 --workers 2
uv run --project python/oracle/live python -m orrery_oracle_live.domains.audit --machine feedback --seed 11 --samples 3
uv run --project python/oracle/live orrery-oracle-live down
```

# Live verification record — 2026-11-07, decision DS-12

On `campaign/decisions` at 54a291c, a clean tree, with the binary built there. The
dataset machine now sends `["base"]` and `["train", "base"]`, which shifts its random
stream, so its pinned seeds were run again.

| Machine | Seed | Requested | Passed | Requests | Checks | Accepted writes naming `base` |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| dataset | 20261029 | 500 × 12 | 500 | 98,616 | 315,228 | 1,388 of 3,431 |
| dataset | 11 | 12 × 8 | 12 | 1,290 | 3,926 | 21 of 56 |

The run does not count the last column. A script outside the repository replayed
each seed's plans through `DatasetMachine.step` with no server and counted every
create and update that carried splits, attachment writes included. Its coverage
counters equal each run's `summary.json`, so it took the run's branches. The
duplicates refused with 409 also named splits and are not in the column: 290 of
742 named `base` at seed 20261029, and 6 of 16 at seed 11.

The lockstep `run` was not repeated: its generator has no datasets, so seed 20261029
of the record above still stands. The audit of this machine, which checks the
archive, SQL rows, metrics and replay, did not run. `validate_schema` stopped it
because `schema.json` pins 24 Postgres migrations and the branch has 28. DS-12 adds
none, so the pin was already behind, and capturing it is a separate review.

This branch predates `deploy/ports.toml`, so lane 7 in `stack.py` is 47000, inside
Linux's ephemeral range. A launcher outside the repository set `BASE` to 27000 for
these runs and changed nothing else: the project was `orrery-w7`.
