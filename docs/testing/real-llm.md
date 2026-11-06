# Real model traffic

Status (2026-11-06): the oracle now predicts from real wire bytes, and a pilot ran
two scenarios on each of three models through a real stack. Usage and design are in
[`python/reality/README.md`](../../python/reality/README.md).

Every number below comes from a real run. Paths are relative to `target/real-llm/`,
which is local and gitignored. The `fix-calc` pilot ran at `9b0fc28` and `big-output`
at `74a6fb1`.

## Pilot: ground truth against orrery

Tokens are prompt (cached included) / cache read / cache write / output. Facts are
the rows in `comparison-*.json` that matched, for the LangSmith and OTel channels.

| Run (`runs/pilot-final-…`) | Calls | Tools (failed) | Tokens | CLI cost | LangSmith | OTel |
| --- | ---: | ---: | --- | ---: | ---: | ---: |
| `fix-calc-claude-haiku-5-5` | 3 | 3 (0) | 9,329 / 8,307 / 1,016 / 436 | 0.018533400000000002 | 56/56 | 56/56 |
| `fix-calc-gpt-6-luna` | 3 | 2 (1) | 53,823 / 46,848 / 0 / 204 | none | 50/50 | 49/50 |
| `fix-calc-gpt-6.1-terra` | 3 | 2 (0) | 55,876 / 48,768 / 0 / 245 | none | 50/50 | 50/50 |
| `big-output-claude-haiku-5-5` | 2 | 2 (1) | 12,813 / 3,484 / 9,325 / 300 | 0.08131279999999999 | 43/43 | 42/43 |
| `big-output-gpt-6-luna` | 4 | 3 (1) | 75,666 / 58,112 / 0 / 133 | none | 63/63 | 63/63 |
| `big-output-gpt-6.1-terra` | 2 | 1 (1) | 37,971 / 29,952 / 0 / 82 | none | 37/37 | 37/37 |

Facts cover run counts by type, tokens including cache, cost, thread, final text,
each call's text, tokens and timing, each tool's input, output and status. The two
misses are RL-002. Parser sums equalled the stream totals on all six runs, and no
tool call named the repository outside the sandbox.

Native channel, spans sent against runs stored:

| Run | Spans sent | Runs stored | Traces | Model runs | Tokens on the wire | Tokens rolled up |
| --- | ---: | ---: | ---: | ---: | --- | --- |
| `fix-calc-claude-haiku-5-5` | 13 | 13 | 1 | 0 | 6 in / 436 out | 0 |
| `fix-calc-gpt-6-luna` | 1,897 | 1,897 | 57 | 0 | 53,823 / 204 | 0 |
| `fix-calc-gpt-6.1-terra` | 1,915 | 1,915 | 57 | 0 | 55,876 / 245 | 0 |
| `big-output-claude-haiku-5-5` | 9 | 9 | 1 | 0 | 4 in / 300 out | 0 |
| `big-output-gpt-6-luna` | 1,736 | 1,736 | 58 | 0 | 75,666 / 133 | 0 |
| `big-output-gpt-6.1-terra` | 1,399 | 1,399 | 56 | 0 | 37,971 / 82 | 0 |

No span was lost and every send was acknowledged. Codex's own totals equal ground
truth exactly, and orrery shows none of them: see RL-003. Claude's `input_tokens`
excludes cached tokens, which it reports under other names.

## Pilot: oracle layers from real bytes

Status of each layer across the six runs, from `oracle-{channel}.json`.

| Layer | LangSmith | OTel | Native |
| --- | --- | --- | --- |
| L0 input, L1 answer, L2 archive | pass | pass | pass |
| L3 stored rows | fail on 1 run (RL-001), else pass and gap | pass and gap | pass and gap |
| L4 blobs | pass on `big-output`; nothing offloaded on `fix-calc` | unchecked | unchecked |
| L5 merged state | fail on 1 run (RL-001), else pass and gap | gap | pass and gap |
| L6, L7 reads | fail on 1 run (RL-001), else pass and gap | gap | pass and gap |
| L8 trace assembly | pass and gap | pass and gap | pass and gap |
| L9 query semantics | pass | pass | pass and gap |
| L10 aggregates | pass and gap | pass and gap | pass and gap |
| L11, L12 jobs | did not run: a tracing run schedules no jobs | same | same |
| L13 metrics | pass | pass | pass |
| L14 replay, L15 logs | did not run | same | same |

"Gap" means the only differences were in fields listed below. On the OTel and native
channels the oracle cannot see most GenAI semantics, so those layers are thin there.
Ground truth covers that channel instead.

## Findings

| ID | Kind | What happens | Evidence | Repro |
| --- | --- | --- | --- | --- |
| RL-001 | Product bug | A JSON number in a payload changes value on ingest: `0.018424799999999998` is stored and served as `0.0184248`, in `inputs` and `outputs` alike. Oracle G1 and data-model 4.1 keep the wire spelling. Real costs hit this because they are sums of binary doubles; on `0.0184248`-style values it is invisible, so it shows up on some runs only. The first failing boundary is archive→events. | `runs/pilot-final-fix-calc-claude-haiku-5-5/oracle-langsmith.json` | `python3 python/reality/repros/rl-001-json-number-digits.py <endpoint>` |
| RL-002 | Product bug, low severity | `first_token_time` from `gen_ai.response.time_to_first_chunk` lands one microsecond early when the double is just below the stated value: 1.001 s is stored as 1,000,999 µs. Data-model 4.1 does not name a rounding rule; truncating drops a microsecond the producer stated. | `comparison-otel.json` of `fix-calc-gpt-6-luna` and `big-output-claude-haiku-5-5` | `python3 python/reality/repros/rl-002-first-token-microsecond.py <endpoint>` |
| RL-003 | Contract gap, needs a decision | A native span that reports a model call but has no `gen_ai.operation.name` is a `chain`, so its tokens reach no rollup. Codex's `handle_responses` sends `gen_ai.usage.*`; Claude's `claude_code.llm_request` sends `gen_ai.system` and `gen_ai.request.model` with tokens in `input_tokens`, `output_tokens`, `cache_read_tokens` and `cache_creation_tokens`. This follows run-type rule 6 of data-model 4.2, so it is not a bug against the contract. A user still sees zero tokens for a real run. | native table above; `runs/pilot-final-*/summary.json` | any `native` channel |
| RL-004 | Oracle coverage gap | The oracle's live decoder refuses the real SDK's streamed zstd frames, which declare no content size. `recorder.operations_of` decompresses first, and the oracle is unchanged. | `python/reality/tests/test_recorder.py` | offline test |
| RL-005 | Observation | `total_cost_usd` is not a Haiku price. The CLI warns `unrecognized_model` and reports `costBasis: unknown`, and the pilot's 0.0185334 equals 4 and 20 USD per million with a 0.2 cache read and an 8 one-hour cache write, exactly. With the cost removed, orrery's price for the same tokens is 0.00042867, which equals its seed row exactly. Orrery's arithmetic is right, and the two figures are not comparable. | `runs/pilot-final-fix-calc-claude-haiku-5-5/resend-*/comparison-langsmith.json` | `just reality resend <run_id> --drop-cost` |
| RL-006 | Observation | By data-model 4.1, a tool result that is JSON text is parsed on the OTLP path: a tool that printed `5\n` reads back as the number 5. The original stays in span attributes. The comparison expects this. | `compare.otlp_payload` | offline test |

RL-001 and RL-002 are strict xfails in `python/reality/tests/test_regressions.py`,
confirmed against a stack at `74a6fb1`. Neither is fixed here.

## Coverage gaps

Fields of real traffic the oracle has no model for. `predict.py` holds the same list
with a reason per field. The oracle was not changed to fit any result.

| Area | Gap |
| --- | --- |
| LangSmith input | `session_name`: the bridge resolves the project id itself |
| LangSmith state | `first_token_time` from `new_token` events; price-table costs; a producer cost is not quantized to `Decimal(18, 9)` |
| OTLP input | Boolean, double and array attributes (`gen_ai.response.time_to_first_chunk`, `llm.cost.total`, `gen_ai.response.finish_reasons`, Codex's `sandboxed`, `aborted` and others), span `events`, `links`, `status`, projects named outside the span |
| OTLP state | `run_type` from `gen_ai.operation.name`, `model`, `provider`, `inputs` and `outputs` from `gen_ai.*`, `thread_id` from `gen_ai.conversation.id`, `extra`, `metadata`, `attributes` beyond span attributes, `error` and offload references for mapped payloads, and token rollups, which depend on `run_type` |
| Aggregates | `first_token_p50_ms`; quantiles differ in the last binary64 digit because the oracle interpolates in exact decimals and the contract names no precision |

## Did not run

- L11, L12, L14 and L15 on real traffic: no evaluators, online rules, archive replay
  or log checks ran.
- OTLP gRPC and JSON, the batch and single-run LangSmith routes: these SDKs chose
  zstd multipart and protobuf.
- More than one run per model and scenario, multi-turn sessions, and a run that
  failed as a whole: the pilot has failing tools, not failing runs.
- Fixes for RL-001 and RL-002, which belong to the product workflow.

## Budget

At the end of this work: 12 Haiku runs of 300, 8 Luna and 6 Terra, with the earlier
interrupted agent's run included. `credits.balance` stayed at its first reading,
`used_percent` stayed 0.0, and no guard stopped a run. Source: `budget.jsonl`.
