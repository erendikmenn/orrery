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
