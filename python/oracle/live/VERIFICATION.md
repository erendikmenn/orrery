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

# Live verification record — 2026-11-07, rules 4 and 5 compared

On `campaign/tooling` at 9915684, lane 5, clean tree, with the binary built in that
worktree. The model of the `ai.*` attributes and of feedback records was written from
the contract before the product source was opened; see the note in
[FINDINGS.md](FINDINGS.md).

| Run | Seed | Requested | Completed sequences | Ingest requests | `ai.*` spans | Divergence groups |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| Lockstep | 20261107 | 100 × 8 | 106 | 773 | 176 | 0 |

The `ai.*` spans covered all 13 operations of rule 6 and its wrappers, an unknown one
and none, every input and output source of section 4.1, the three model names, 85
`ai.usage.tokens` and 121 first chunks, each SDK metadata key, and all 15 sources the
traffic declares above them. `summary.json` counts each as `ai-*`.

[rules-5-mapping.json](repros/rules-5-mapping.json) replayed with no divergence, and so
did the eight older plans except the known ones: G4 (quantile-rounding) and P3
([ai-usage-tokens-rank.json](repros/ai-usage-tokens-rank.json), 8 groups at the
token count). All six audits passed 3 of 3 samples at seeds 11 to 13, 1,922 requests and
4,741 checks; the feedback audit compared 32 archived rows and 12 stored ones, including
8 batched requests with a refused entry, and recorded G6 in 2 of the 3 feedback samples. The feedback machine
passed 12 of 12 sequences at seed 11.

Each new comparison was proved by a mutant of the product, built in a separate target
directory and restored before any commit. The rules 5 plan and audit columns ran at
9915684. The seeded column ran on the working tree just before those commits: the same
model, with traffic that differs only in how `settled` treats an embedding, which keeps
its tokens since.

| Mutant (file) | Change | Rules 5 plan | Seeded lockstep |
| --- | --- | --- | --- |
| `model-order` (otlp/normalize.rs) | `AI_SDK_MODEL_ATTRIBUTES` reversed | 6 groups | 10 groups, 12 × 8 |
| `model-dropped` | `ai.model.id` removed from it | 9 | 15, 30 × 10 |
| `provider-dropped` | `AI_SDK_PROVIDER_ATTRIBUTES` empty | 9 | 10, 12 × 8 |
| `run-type-stream` (run/run_type.rs) | `ai.streamText.doStream` no longer `llm` | 21 | 16, 12 × 8 |
| `run-type-embed` | `ai.embedMany.doEmbed` no longer `embedding` | 11 | 6, 30 × 10 |
| `run-type-tool` | `ai.toolCall` typed `chain` | 6 | 6, 12 × 8 |
| `input-order` (otlp/messages.rs) | `ai.prompt` before `ai.prompt.messages` | 6 | 10, 12 × 8 |
| `input-first` | `AI_SDK_INPUT_RULES` ahead of the others | 8 | 17, 30 × 10 |
| `output-parsed` | `ai.response.text` parsed, not kept as text | 6 | 17, 12 × 8 |
| `output-order` | `ai.response.toolCalls` before `ai.response.object` | 6 | 15, 12 × 8 |
| `first-chunk` | milliseconds divided by 100 | 8 | 8, 12 × 8 |
| `metadata-dropped` (otlp/metadata.rs) | `ai.telemetry.metadata.` not read | 31 | 126, 12 × 8 |
| `tokens-anywhere` | `ai.usage.tokens` read off embeddings | 2 | 16, 12 × 8 |
| `tokens-dropped` | `ai.usage.tokens` never read | 17 | 8, 30 × 10 |
| `companion-comment` (feedback/writer.rs) | companion row without its comment | audit 6 of 6 seeds fail | |
| `companion-score` | companion row without its value | 6 of 6 | |
| `companion-version` | companion version one higher | 6 of 6 | |

The unmutated binary gave no group at seed 20261107, at 60 × 8 and at 100 × 8. Four
mutants survived the 12-sequence seed and were found at 30 × 10, seed 20261108, which
had no unmutated run; every group there names only the fields the mutant changed. A
review found that this column neither had a baseline for those four nor ran the committed
generator; the record below reruns every mutant with one. With the new row
comparison switched off, the audit missed `companion-comment` in 4 of 6 seeds and
`companion-score` in 2 of 6, leaving them to the replay check.

```sh
export ORACLE_LANE=5
uv run --project python/oracle/live orrery-oracle-live up
uv run --project python/oracle/live orrery-oracle-live run --sequences 100 --steps 8 --seed 20261107
uv run --project python/oracle/live orrery-oracle-live replay python/oracle/live/repros/rules-5-mapping.json
uv run --project python/oracle/live python -m orrery_oracle_live.domains.audit --seed 11 --samples 3
uv run --project python/oracle/live python -m orrery_oracle_live.domains.runner feedback --sequences 12 --steps 8 --seed 11 --workers 2
uv run --project python/oracle/live orrery-oracle-live down
```

The mutants and their runner are not committed. gRPC, S3, cost on `ai.*` spans and
replay under a recorded earlier rules version were not run.

# Live verification record — 2026-11-08, review of rules 4 and 5

On `campaign/tooling` at 7a03f0d, lane 5, clean tree, with the binary built in that
worktree from the same product source as above. These runs follow the review's fixes:
the G6 check accepts only `create`, each feedback id's newest stored row is held to its
last write, batched entries follow their request's run operations, every column of
data-model 10 is compared and sent, the search fold maps U+0130 and U+0131, and the
traffic sends the rules-5 edges and the first chunks of [P4](FINDINGS.md).

| Run | Seed | Requested | Completed sequences | Ingest requests | Divergence groups |
| --- | --- | --- | ---: | ---: | ---: |
| Lockstep | 20261107 | 100 × 8 | 106 | 782 | 8, all P4 |
| Lockstep, mutant baseline | 20261108 | 30 × 10 | 32 | 295 | 8, all P4 |

The eight groups are P4's: `/first_token_time` at L3, L5 (three reads), L6 and L7, and
`/first_token_p50_ms` in project and bucket totals. Of the plans in `repros/`,
`first-chunk-truncated` (P4), `ai-usage-tokens-rank` (P3) and `quantile-rounding` (G4)
diverged as recorded and the other ten replayed with none, `rules-5-edges` included. All
six audits passed 3 of 3 samples at seeds 11 to 13, 1,976 requests and 4,870 checks, and
recorded G6 in 2 of the 3 feedback samples. The feedback machine passed 12 of 12
sequences at seed 11, 847 requests.

Each product mutant was built in a separate target directory, its source restored before
any commit, and run against the same stack. "New" counts the groups the unmutated
binary did not show in the same run: the rules-5 plan and the edges plan pass on it, and
the 30 × 10 lockstep shows only P4.

| Mutant | Change | `rules-5-mapping` | `rules-5-edges` | 30 × 10 lockstep |
| --- | --- | ---: | ---: | ---: |
| `model-order` | `AI_SDK_MODEL_ATTRIBUTES` reversed | 6 | 0 | 10 |
| `model-dropped` | `ai.model.id` removed from it | 9 | 0 | 21 |
| `provider-dropped` | `AI_SDK_PROVIDER_ATTRIBUTES` empty | 9 | 0 | 20 |
| `run-type-stream` | `ai.streamText.doStream` no longer `llm` | 21 | 6 | 44 |
| `run-type-embed` | `ai.embedMany.doEmbed` no longer `embedding` | 11 | 0 | 0 |
| `run-type-tool` | `ai.toolCall` typed `chain` | 6 | 0 | 12 |
| `input-order` | `ai.prompt` before `ai.prompt.messages` | 6 | 0 | 7 |
| `input-first` | `AI_SDK_INPUT_RULES` ahead of the others | 8 | 0 | 13 |
| `output-parsed` | `ai.response.text` parsed, not kept as text | 6 | 0 | 22 |
| `output-order` | `ai.response.toolCalls` before `ai.response.object` | 6 | 0 | 21 |
| `first-chunk` | milliseconds divided by 100 | 8 | 0 | 0 |
| `metadata-dropped` | `ai.telemetry.metadata.` not read | 31 | 6 | 165 |
| `tokens-anywhere` | `ai.usage.tokens` read off embeddings | 2 | 0 | 29 |
| `tokens-dropped` | `ai.usage.tokens` never read | 17 | 0 | 10 |
| `rule6-before-3` (run/run_type.rs) | the four model calls typed `llm` before rule 3 | 0 | 6 | 6 |
| `thread-1024-strict` (thread.rs) | a 1,024-byte thread id refused | 0 | 4 | 14 |
| `empty-value-present` (otlp/messages.rs) | an empty `input.value` read as present | 0 | 7 | 27 |

Two mutants give no new group at 30 × 10. `run-type-embed` is caught only by the plan.
`first-chunk` changes the same fields as P4, so its groups are P4's; the run shows it only
as more failing steps (`/first_token_time` at L3 on 116 steps against 93, and
`/first_token_p50_ms` on 22 against 11). Until P4 is fixed, the lockstep cannot tell a
first-token regression from P4 by its groups, and the rules-5 plan is the check that does.

The feedback audit ran 6 samples at seeds 11 to 16 under each feedback mutant; the
unmutated binary failed none.

| Mutant (file) | Change | Failing samples |
| --- | --- | ---: |
| `companion-comment` (feedback/writer.rs) | companion row without its comment | 6 of 6 |
| `companion-score` | companion row without its value | 6 of 6 |
| `companion-version` | companion version one higher | 6 of 6 |
| `companion-extra` | companion row without `extra` | 6 of 6 |
| `companion-source` | companion row without `source_metadata` | 3 of 6 |
| `error-flag-ignored` (langsmith/feedback.rs) | LangSmith `error` flag not read | 4 of 6 |

```sh
export ORACLE_LANE=5
uv run --project python/oracle/live orrery-oracle-live up
uv run --project python/oracle/live orrery-oracle-live run --sequences 100 --steps 8 --seed 20261107
uv run --project python/oracle/live orrery-oracle-live run --sequences 30 --steps 10 --seed 20261108
uv run --project python/oracle/live orrery-oracle-live replay python/oracle/live/repros/rules-5-edges.json
uv run --project python/oracle/live python -m orrery_oracle_live.domains.audit --seed 11 --samples 3
uv run --project python/oracle/live python -m orrery_oracle_live.domains.runner feedback --sequences 12 --steps 8 --seed 11 --workers 2
uv run --project python/oracle/live orrery-oracle-live down
```

The mutants and their runner are not committed. The mutant audits used the audit's
sample function without its clean-tree gate, since a mutant binary is not the committed
build. gRPC, S3, cost on `ai.*` spans and replay under a recorded earlier rules version
were not run.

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
