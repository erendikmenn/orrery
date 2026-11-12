# Live oracle campaign

This standalone uv workspace keeps all campaign dependencies and changes inside
`python/oracle`. It imports the independent oracle core as an editable dependency.
It never imports the product or its tests. Python 3.12 is required.

```
cargo build -p orrery-server
uv sync --project python/oracle/live --locked
uv run --project python/oracle/live orrery-oracle-live up
uv run --project python/oracle/live orrery-oracle-live down
```

The launcher owns only its lane's compose project and ports, and its recorded
server PID. `ORACLE_LANE=N` selects the lane of worktree N: project `orrery-wN`,
ports at the start of its range in [deploy/ports.toml](../../../deploy/ports.toml)
plus 123/900 (ClickHouse), 532 (Postgres), 333 (S3), 484 (HTTP) and 317 (gRPC);
the default is lane 3. It strips inherited
product configuration and credentials. Generated state goes in the ignored
`python/oracle/.campaign` directory. `down` removes only this project's volumes.

Additional dependency licenses: Hypothesis MPL-2.0, sortedcontainers Apache-2.0,
asyncpg Apache-2.0, opentelemetry-proto Apache-2.0, protobuf BSD-3-Clause,
types-protobuf Apache-2.0. httpx BSD-3-Clause and the core's dependencies were
already approved. The nested lockfile pins transitive versions independently.

## Running and reproducing

```
uv run --project python/oracle/live orrery-oracle-live run --sequences 500 --steps 12 --seed 20261029
uv run --project python/oracle/live orrery-oracle-live replay path/to/step-1.plan.json --output python/oracle/.campaign/repro
uv run --project python/oracle/live orrery-oracle-live minimize path/to/step-1.plan.json --signature 'L3:C3/C4 raw event conservation:/attributes' --output python/oracle/.campaign/minimized
```

Discovery records every failing step as JSON + static HTML, keeps the entire
request/operation/answer/observation ledger, and continues so a known finding
cannot prevent 500 sequences from running. `summary.json` counts actual completed
nonempty sequences and requests; it also records each first failing operation
plan. `--strict` raises at the first divergent step and enables Hypothesis's
native shrinking. The explicit minimizer additionally deletes operations and
simplifies their parameters while retaining the same invariant and diff paths.
Replays allocate fresh identities and rebase producer times to the current clock;
the relative ordering/skew and exact resends are preserved. No API key is needed.

Each sequence creates its own three workspaces, each with a project, so a sequence
is one replayable unit and a long run keeps no other sequence's archive in memory.
Besides delivering and resending runs, a sequence may add a workspace price row
(E12: `POST /api/v1/model-prices` for one of its own model names or a seeded global
one, with a priority, a `valid_from` before or after its runs and a cache-read
detail) and deliver an LLM run that states a model and tokens but no cost; the model
prices each event with `orrery_oracle.model.pricing` over the seeded global rows,
read once from the same API, and the rows the sequence added, so a row never prices
an event received before it. It may also rename or delete a project through either
API in a fourth workspace and send its old name again (E13): the earlier run keeps
its project, the name now creates a new one, and the old project reads renamed or
404. `summary.json` counts sent requests (`operations`), the operations they decoded
(`decoded_operations`) and, per IO 2.2 entry point, the completed sequences that
wrote to it (`entry_points`).

Volume runs in parallel need one server per campaign process, because the C5 check
compares that process's own counters. `serve --count N` starts N supplemental
servers on the lane's stores (HTTP at the lane base + 500 + i, gRPC + 600 + i;
`down` and `unserve` stop them by recorded PID), and

```
uv run --project python/oracle/live python -m orrery_oracle_live.volume \
  --endpoints <comma-separated> --runs 200 --sequences 100 --seed 2026111100 \
  --output python/oracle/.campaign/volume
```

runs seeded `run` campaigns, one per free server, and adds their summaries up in
`volume-summary.json` with every divergence and the run that found it. It requires a
clean committed tree, as the domain runner does. The domain runner's summary counts
writes (requests other than reads) and, per entry point, the sequences that wrote
to it; there E13 counts only a rename or delete, since every sequence creates its
project.

Each tracing step also counts the IO 10.3 corner it reached, from the model's own
state (`corner-*` coverage keys): duplicate creates answered 409 or dropped, an end
before its start, an update after an end, a second end earlier or later, an active
clamp, ties by phase and by `seq`, an orphan child, offloaded fields, NUL and lone
surrogates, and computed costs.

Two more domain machines drive what the generated traffic could not reach. `experiment`
(E10) runs orrery's own runner through the real eval worker against the fault stub of
D10: `serve-worker` starts a server that supervises the worker, holds a master key it
generates and never writes, and allows the loopback host for provider calls; the stub
listens on the lane base + 850 and answers, throttles with a 429 once per repetition, or
refuses with a 400, as each example's input says, and an example without the template
variable is a target error. The model predicts the progress counts, each item's target
run (deterministic id, project, reference example, output or error, rolled-up tokens),
each run's evaluator feedback and the aggregates. Its worker leases every workspace's
jobs, so `queue` and `rule` never run beside it. `evaluate` (E7) runs the LangSmith SDK's
`evaluate()` (0.14.13, an added dependency of this package) with a local target and two
code evaluators and predicts the experiment's root runs per example and repetition, its
errored runs and its aggregates.

`python -m orrery_oracle_live.replay_gate` replays workspaces of the archive with
`orrery replay`, many processes at a time, each replaying one workspace or a `--chunk` of
them one after another (every process loads all model price rows first), into a fresh `replay_*`
database migrated once, and compares each workspace's live and replayed `run_events`,
`feedback_v2 FINAL`, `run_attachments FINAL` and `runs_merged` by SHA-256 over the sorted
rows, payload pointers by size and BLAKE3 only (a fresh replay writes its payloads under
`replays/`). The expected replay is the live state minus what data-model 8.4 omits (the
runs of a project deleted since) and with the moves it states (a renamed project's old
name resolves to the later project that took it). `--reads` serves the replica with an
`api` server and compares `GET /api/v1/runs/{id}` with the live server's answer for
every run the contract leaves alone.

A read answered 503 with `Retry-After` (the trace store's read deadline under load,
architecture 5.1) is sent again after that wait, at most three times, as the next attempt
of the same send in the ledger, and counted as `read-503-retried`; an ingest request or
another write is never resent, so its 503 stays a divergence.

Defaults follow the oracle's written gap policies. `--has-start all_starts`,
`--missing-parent-time current_child`, and `--error-encoding raw` expose alternatives.
Every report states the policy used. Changing policies is not a product fix.

## Reviewed mapping rules

Each protocol family counts its own versions, and `normalize.REVIEWED_RULES` names
the one this model was read against: LangSmith 5, OTLP 9. A new version is refused
until it has been read and added here; `capture-schema` is the same kind of review.
Read is not compared: the table says what the model does with each version.

| Version | What it changed (data-model) | Model |
| --- | --- | --- |
| 2 | Payload number tokens are preserved (ADR 0024) | Payloads are compared as canonical JSON with exact tokens (LG2 in FINDINGS.md), and offloaded bytes exactly, so it predicts this unchanged |
| 3 | Counts are finite mathematical integers: `3`, `3.0`, `3e0` (section 9) | `token_count` already reads these, and drops the rest |
| 4 | Feedback rows are archived as `orrery-feedback` companions, with `feedback_materialized` on the original | The lockstep sends no feedback. The feedback audit predicts every record's operation, version and row from the requests it sent, then holds each stored row to the prediction of its version. Each id's newest stored row must be at its last write's version, and no stored row at a version no write had |
| LangSmith 5 | A patch with an empty `extra` provides nothing (section 5.3) | `normalize` drops it, and every provided `extra` sets the map, empty without a `metadata` key |
| OTLP 5 | OTLP `ai.*` attributes are read, ranked last (section 4.1) | [span_mapping.py](src/orrery_oracle_live/span_mapping.py) models them from sections 4.1, 4.2, 7 and 9, and the lockstep's `deliver_ai` rule sends them through both OTLP encodings |
| OTLP 6 | A reported OTLP cost keeps its source number in `usage_details` (section 9) | `model.usage` keeps the source number in `detail` and rounds only the typed cost; the usage variant of an OTLP span reports `llm.cost.total` = `0.023993399999999998`, and OTLP numbers compare by binary64 value |
| OTLP 7 | Producer profiles: a span no earlier rule types is `llm` on a Claude Code or Codex row, and section 9 reads the row's own token names, each only where the standard names give none (sections 4.1, 4.2 rule 7 and 9) | `span_mapping.producer` reads the two rows from the contract's table, with the scope an `Operation` now carries from its request; `model.usage.profile_counts` gives Claude's checked input sum and Codex's reasoning detail, ranked after every other source; `codex.turn.token_usage.*` is declared and read by nothing. The lockstep sends no producer span, since its `otlp` driver names no scope: unit tests in `test_span_mapping.py` and `test_normalize.py` cover the rows |
| OTLP 8 | A first-chunk delay in seconds or milliseconds is the decimal its value spells, truncated to whole microseconds (section 4.1); P4 in [FINDINGS.md](FINDINGS.md) | `span_mapping.first_token_time` already read `Decimal(str(value))`, Python's shortest round-trip form, which is the same reading, and refuses sub-microsecond values, so the model is unchanged; the traffic keeps sending 1001 and 4.1 ms and 1.001 s |
| OTLP 9 | An AI SDK embedding's `ai.usage.tokens` is its input count only when `gen_ai.usage.input_tokens`, `gen_ai.usage.prompt_tokens` and `llm.token_count.prompt` give none (sections 4.1 and 9); P3 in [FINDINGS.md](FINDINGS.md) | `model.usage.otel_usage` already ranked it last, so the model is unchanged; the traffic keeps sending it beside a higher source (`prompt-tokens`, `openinference-tokens`) |

`span_mapping` declares the OTLP attributes it reads. It refuses any other name a rule
reads, and any `ai.*` name the contract does not mention only reaches the raw attributes.
Sources above the `ai.*` ones are declared where the traffic sends them to prove the rank,
or where a real exporter sends them: `gen_ai.provider.name`, `gen_ai.input.messages` and
`gen_ai.output.messages` (a JSON list, `{"messages": [...]}`, empty or not, as the source's
own arrow in section 4.1 says), `gen_ai.tool.call.arguments` and `.result`, the cache-write
count `gen_ai.usage.cache_creation.input_tokens`, `gen_ai.usage.reasoning.output_tokens`
and the `invoke_agent` operation (rule 3: `chain`, with `ls_agent = "true"`). The lockstep
does not send those, so only unit tests and real traffic through `python/reality` hold
them to the product. An agent that rule 1 types first, or that sends `ls_agent` itself,
is refused: the contract gives no answer for either.
[ai_traffic.py](src/orrery_oracle_live/ai_traffic.py) draws each source on its own, so a
span can hold any subset of a source list. The model names are synthetic, because section
9 would price a real one: cost on an `ai.*` span is not compared. The lockstep has no gRPC,
so neither is that encoding, and replay under a recorded earlier version is not exercised.

The contract leaves these open, and the traffic stays off them:

- Which spans count as model calls ([G5](FINDINGS.md)): `settled` drops `ai.model.*`
  from an embedding or tool call, and `ai.model.*` and `ai.usage.tokens` from a span typed
  before rule 6. Strict xfails in `tests/test_ai_traffic.py` name each case.
- Whether the items of an array attribute are JSON text. The SDK sends `ai.values` that
  way, so the traffic sends items that are not JSON, which both readings agree on.
- How a first chunk rounds below a microsecond. The SDK's doubles reach that far, so
  `span_mapping` refuses them and the traffic sends whole microseconds. These include
  1001 ms, 4.1 ms and 1.001 s, which a double holding seconds cannot represent exactly;
  the product truncates them a microsecond short ([P4](FINDINGS.md)).

The audit compares every column data-model 10 defines for run feedback, in the archived
record and in the stored row, which adds `is_deleted`. The feedback machine's creates send
`extra` (with and without `error`), LangSmith's `error` flag and `feedback_source`, the
key's own `feedback_config`, pairwise ids, and the native `source_type`. `source_type` is
compared only when sent, because the contract gives it no default. Batched `feedback.{id}`
parts are included, with a refused entry keeping its position and the request's run
operations ahead of its entries. Thread and project feedback and the native
`source_run_id` are not sent. Annotation submissions and evaluator jobs get the
conservation checks only.

Verification for this nested workspace (in addition to the root `just check`):

```
uv run --project python/oracle/live ruff check python/oracle/live
uv run --project python/oracle/live ruff format --check python/oracle/live
uv run --project python/oracle/live mypy --config-file python/oracle/live/pyproject.toml python/oracle/live/src
uv run --project python/oracle/live pytest python/oracle/live/tests
```

`provenance.json` records the git revision and SHA-256 of the independent model,
live adapter, SQL, schema pin, lockfile and written contracts. It is captured before
sending campaign operations. Mapping-rule versions other than the reviewed ones
below stop comparison at the archive boundary. A supplemental server may be selected with `--endpoint`;
only loopback HTTP endpoints in the lane's port range are accepted. This permits separate
per-process metric measurements while using disjoint workspaces in the same owned
compose project. It never selects the shared default-port instance.
