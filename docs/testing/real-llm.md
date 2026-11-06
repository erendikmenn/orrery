# Real model traffic

Status (2026-11-06): the oracle now predicts from real wire bytes, and a pilot ran
two scenarios on each of three models through a real stack. Orrery's evaluator path
ran on the same subscription models through a loopback chat bridge, and four of the
lab's nine framework apps ran on them. Usage and design are in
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

## Evaluator path on subscription models

`just reality evaluate --tag final2` at `3f30a16`, report in
`evaluation/final2/report.json`: 494 checks, none failed, and no stage skipped. Every
model call went through queue, worker, LLM proxy, egress policy, bridge and CLI. The
stored credential holds a dummy key, and `127.0.0.1` is allowed on this stack only.

| Stage | What ran | Result |
| --- | --- | --- |
| Credential | Test from the API and a `credential_check` job, on each model | 6 of 6 answered |
| Real traces | `fix-calc` and `cannot-fix` on each model, through the langsmith SDK | Sandbox ground truth: 3 finished, 3 not; no tool call named the repository |
| Online rules | One judge rule per model on the project, created before the traces arrived | 18 jobs succeeded, 18 feedback entries |
| Dry run | Each judge on a stored trace through `/evaluators/test` | 3 previews, no feedback stored |
| Experiments | Three orrery runner experiments on one dataset, each target judged by another model, plus a code evaluator | 9 targets and 18 evaluations succeeded |
| Annotation queue | Items chosen by orrery's feedback filter, reviewed by a script | 6 items, exactly the runs a judge marked false; 5 completed, 1 skipped |
| Outage | The bridge answers 503 once, with no CLI run | Second attempt succeeded; the trace keeps both attempts and ends in `success` |
| Refused model | A judge on a model the bridge refuses | 2 refusals, no CLI run, no run counted, an error preview, one attempt |

Each stored model call is matched to the CLI run that served it by model, message
digest and answer, and each ledger record backs one stored call. Stored tokens,
job usage and experiment aggregates all equal what the CLI reported. Each feedback
entry names its evaluator and points at the job's evaluator run, which is a `chain`
in the `evaluators` project.

The 53 jobs were 41 `evaluate_run`, 9 `run_experiment_target` and 3
`credential_check`, all succeeded. Polling at 200 ms saw only legal transitions, such
as `queued > leased > succeeded`, and the timestamps of every job were in order. The
bridge answered 46 calls with 551,292 prompt and 2,218 completion tokens; median call
time was 2.8 s on Haiku, 4.7 s on Luna and 4.5 s on Terra.

Verdicts are a property of the models and are reported, not asserted. Against
ground truth, each judge got 6 of 6 traces and 3 of 3 experiment answers right. The
third example has a deliberately wrong reference, and all three judges marked it
false, so each experiment's `matches_reference` average is 0.667.

| Target | Judge | Runs | Errors | Prompt tokens | Completion tokens | Orrery's price (USD) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `claude-haiku-5-5` | `gpt-6.1-terra` | 3 | 0 | 1,707 | 14 | 0.0001777 |
| `gpt-6-luna` | `claude-haiku-5-5` | 3 | 0 | 52,357 | 16 | 0.0052437 |
| `gpt-6.1-terra` | `gpt-6-luna` | 3 | 0 | 54,238 | 16 | 0.054318 |

## Framework apps on subscription models

`just reality frameworks --tag final` at `fac0300`, report in
`frameworks/final/report.json`: each app unchanged, on each of the three models.
"Worked" means the app exited cleanly, the lab's reconciliation of producer against
orrery passed, and the lab's usage audit found stored tokens equal to the bridge's.

| App | Result | Why | Runs reconciled |
| --- | --- | --- | ---: |
| `langgraph` | Worked on all three | Two plain chat calls | 5 |
| `llamaindex` | Worked on all three | One chat call over local retrieval | 24 |
| `raw-otel` | Worked on all three | One streamed call; its tool span is scripted by the app | 4 |
| `vercel` | Worked on all three | `generateText` and `streamText` | 4 |
| `langchain` | **Not run on subscription models** | Haiku: refused, sends `tools`. Luna and Terra: `langchain-openai` picks the Responses API by model name, which the bridge does not serve | not checked |
| `openai-agents` | **Not run on subscription models** | Refused: sends `tools` for its handoff | not checked |
| `pydantic-ai` | **Not run on subscription models** | Refused: sends `tools` | not checked |
| `smolagents` | **Not run on subscription models** | Refused: sends `tools` | not checked |
| `crewai` | **Not run on subscription models** | Refused: sends `tools`, three times per run | not checked |

No tool call was faked. The five apps ended on refused requests, and no CLI run was
spent on them. The apps that worked streamed one finished chunk, so
they say nothing about first-token latency.

## Findings

| ID | Kind | What happens | Evidence | Repro |
| --- | --- | --- | --- | --- |
| RL-001 | Product bug | A JSON number in a payload changes value on ingest: `0.018424799999999998` is stored and served as `0.0184248`, in `inputs` and `outputs` alike. Oracle G1 and data-model 4.1 keep the wire spelling. Real costs hit this because they are sums of binary doubles; on `0.0184248`-style values it is invisible, so it shows up on some runs only. The first failing boundary is archive→events. | `runs/pilot-final-fix-calc-claude-haiku-5-5/oracle-langsmith.json` | `python3 python/reality/repros/rl-001-json-number-digits.py <endpoint>` |
| RL-002 | Product bug, low severity | `first_token_time` from `gen_ai.response.time_to_first_chunk` lands one microsecond early when the double is just below the stated value: 1.001 s is stored as 1,000,999 µs. Data-model 4.1 does not name a rounding rule; truncating drops a microsecond the producer stated. | `comparison-otel.json` of `fix-calc-gpt-6-luna` and `big-output-claude-haiku-5-5` | `python3 python/reality/repros/rl-002-first-token-microsecond.py <endpoint>` |
| RL-003 | Contract gap, needs a decision | A native span that reports a model call but has no `gen_ai.operation.name` is a `chain`, so its tokens reach no rollup. Codex's `handle_responses` sends `gen_ai.usage.*`; Claude's `claude_code.llm_request` sends `gen_ai.system` and `gen_ai.request.model` with tokens in `input_tokens`, `output_tokens`, `cache_read_tokens` and `cache_creation_tokens`. This follows run-type rule 6 of data-model 4.2, so it is not a bug against the contract. A user still sees zero tokens for a real run. | native table above; `runs/pilot-final-*/summary.json` | any `native` channel |
| RL-004 | Oracle coverage gap | The oracle's live decoder refuses the real SDK's streamed zstd frames, which declare no content size. `recorder.operations_of` decompresses first, and the oracle is unchanged. | `python/reality/tests/test_recorder.py` | offline test |
| RL-005 | Observation | `total_cost_usd` is not a Haiku price. The CLI warns `unrecognized_model` and reports `costBasis: unknown`, and the pilot's 0.0185334 equals 4 and 20 USD per million with a 0.2 cache read and an 8 one-hour cache write, exactly. With the cost removed, orrery's price for the same tokens is 0.00042867, which equals its seed row exactly. Orrery's arithmetic is right, and the two figures are not comparable. | `runs/pilot-final-fix-calc-claude-haiku-5-5/resend-*/comparison-langsmith.json` | `just reality resend <run_id> --drop-cost` |
| RL-006 | Observation | By data-model 4.1, a tool result that is JSON text is parsed on the OTLP path: a tool that printed `5\n` reads back as the number 5. The original stays in span attributes. The comparison expects this. | `compare.otlp_payload` | offline test |

| RL-007 | Observation | A bridged call's `prompt_tokens` is the CLI's whole request, its own system prompt included: `Reply with the word OK.` reports 561 on Haiku, 17,445 on Luna and 18,070 on Terra. Orrery's prices on these calls are its price table applied to those tokens. Nothing was billed: the runs are on subscription plans, and `credits.balance` did not change. | `evaluation/final2/report.json` | `just reality evaluate` |
| RL-008 | Observation | With a field named `task_done`, Luna answered `"No; ..."` beside `"task_done": true` on two rule jobs and one dry run. Orrery stored what the model said, which the ledger confirms. Renamed `agent_finished`, with a description, it scored 6 of 6 in `try3` and `final2`. Orrery has no check of a comment against a score, and none is claimed. | `evaluation/try1/report.json`; `runs/bridge-eval-try1-*/bridge-response.json` | `just reality evaluate` |
| RL-009 | Observation | The same prompt with the same answer reported 18,206 and then 18,204 prompt tokens, so a digest alone cannot tie a stored call to its CLI run. The check prefers exact tokens and lets each record back one call. | `evaluation/try2/checks.json` | offline test |

RL-001 and RL-002 are strict xfails in `python/reality/tests/test_regressions.py`,
confirmed against a stack at `74a6fb1`. Neither is fixed here. The evaluator path and
the framework runs found no new product bug.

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

- L11, L12, L14 and L15 on real traffic. Evaluators and online rules now run on real
  models, but the oracle's job layers were not pointed at them, and no archive replay
  or log check ran.
- Native tool calling on subscription models, and with it the five apps above. A CLI
  runs its own tools and has no way to hand a call back to a framework.
- `max_tokens`, `temperature` and other sampling parameters: a CLI cannot honor them.
  The bridge ignores them and lists them per call in `bridge.jsonl`.
- Rule backfills, dataset-targeted rules, experiment cancel and retry, and repetitions.
- OTLP gRPC and JSON, the batch and single-run LangSmith routes: these SDKs chose
  zstd multipart and protobuf.
- More than one run per model and scenario, multi-turn sessions, and a run that
  failed as a whole: the pilot has failing tools, not failing runs.
- Fixes for RL-001 and RL-002, which belong to the product workflow.

## Budget

At the end of this work: 115 Haiku runs of 300, 107 Luna and 103 Terra, with the
earlier interrupted agent's run and every bridged call included. `credits.balance`
stayed at its first reading, `used_percent` stayed 0.0, and no guard stopped a run.
Source: `budget.jsonl`.
