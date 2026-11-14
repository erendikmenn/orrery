# Real model traffic

Status (2026-11-11): the live rerun on Linux ran: 14 scenarios on each of the three models,
new model runs through crates tree `a9a6d467`, which holds the fixes of RL-001, RL-012 and
RL-013 and RL-003's producer profiles: see
[`live-linux`](#live-linux-live-runs-on-crates-tree-a9a6d467). No layer of any of its 122
real cases fails, and RL-001, RL-003 and RL-013 hold on live traffic. Before it, the field
campaign's bytes were replayed on the same tree in
[`field-rl003`](#field-rl003-the-same-bytes-on-crates-tree-a9a6d467) and on crates tree
`058a887` in [`field-linux`](#field-linux-a-byte-replay-on-crates-tree-058a887): real
traffic resent, not new model runs.
Before that, real traffic and the traffic our tests assume went through one stack, layer
by layer, and every difference has a class: see
[In the mock it was like this](#in-the-mock-it-was-like-this). Real wire bytes replay at no
model cost. The oracle learned to predict from real wire bytes, a pilot ran two scenarios
on each of three models, orrery's evaluator path ran on the same models through a loopback
chat bridge, and four of the lab's nine framework apps ran on them. Usage and design are
in [`python/reality/README.md`](../../python/reality/README.md).

Every number below comes from a real run. Paths are relative to `target/real-llm/`,
which is local and gitignored. The comparison ran at `fceaf1c`, the `fix-calc` pilot at
`9b0fc28` and `big-output` at `74a6fb1`.

## In the mock it was like this

Orrery's tests feed it made-up traffic. To see how far that is from the real thing, each
scenario got a mock twin: the same work, written the way the existing fixtures assume
it, committed before any comparison ran and not changed afterwards. Then 15 twins and 18
real runs (three scenarios, three models, two runs each, three channels: 54 real cases)
went through one stack, and everything each layer held was compared. The full report,
with every finding and its evidence, is `reports/final.html`.

The two sides differ in 3,110 places. Most of that is our fixtures, not orrery.

| Class | Findings | Differences | What it means |
| --- | ---: | ---: | --- |
| Orrery bug | 2 | 11 | Orrery changed something it should have kept, or broke an order the contract states |
| Oracle or contract gap | 4 | 463 | Nobody decided, or the oracle cannot judge it yet |
| Mock unrealistic | 24 | 2,063 | Reality does this and the fixture does not: improve the fixture |
| Expected model variance | 2 | 573 | It changes from run to run by itself: no test should pin it |

The stack itself held up, but for the two findings below. All 1,746 ground-truth facts
matched, on both SDK channels of all 18 runs. `orrery replay` rebuilt all 69 cases and every
read came back equal. All 739 evaluator jobs succeeded, one per root and each with one
feedback row. Operation metrics equal the operations sent on every case. The server logged
1,026 lines and its worker 1,479 from the first send to the end, with no warning, error or
payload text (`compare/final/logs.json`), and no tool call named a path outside its sandbox.

### One input from start to end

Scenario `fix-calc` on Haiku through the LangSmith SDK, next to the twin `e2e-langsmith`.
The prompt asks the agent to fix `add` in `calc.py`, which subtracts, and to create
`NOTES.txt`.

**In reality** the model made 3 calls and 3 tool calls in 5.1 seconds. It read the file,
then edited it and wrote the note in one parallel step, and answered: "Fixed `add` in
calc.py to return `a + b` instead of `a - b`, and created NOTES.txt containing "fixed"."

**In the mock** a fixture steps through one call per tool, 4 calls and 3 tools in 0.7 ms,
each call reporting the same 7 tokens in and 3 out, and answers `echo ok`.

| Layer | What it is | Real | Mock |
| --- | --- | --- | --- |
| L0 On the wire | The bytes sent | 7 operations, 16,641 bytes, 9,320 tokens in, 433 out, nested 5 deep, em dashes in the text | 8 operations, 15,620 bytes, 28 in, 12 out, nested 3 deep, pure ASCII |
| L1 Answer | What orrery said back | HTTP 202 | HTTP 202 |
| L2 Archive | The untouched copy | 1 record, 16,641 bytes | 1 record, 15,620 bytes |
| L3 Stored events | One row per event | 7 rows, 35 columns filled, among them model, provider, thread, tags, cost, first-token time | 8 rows, 28 columns filled, none of those |
| L4 Blobs | Payloads over 64 KiB | None | None |
| L5 Merged state | One current row per run | 7 runs, all success | 8 runs, all success |
| L6 orrery API | A run as orrery returns it | 1 chain, 3 llm, 3 tool; 3 with a cost, 3 with a first-token time | 1 chain, 4 llm, 3 tool; no cost, no first-token time |
| L7 LangSmith API | A run as the SDK reads it | Reads back whole | Reads back whole |
| L8 Trace tree | Parents and children | 7 runs, 1 level, 9,753 tokens | 8 runs, 1 level, 40 tokens |
| L9 Search | What the runs table finds | The word is in 5 runs | The word is in 4 runs |
| L10 Totals | Project statistics | 1 thread, cost and first-token figures | No thread, no cost, no first-token figure |
| L11 Jobs | Work the traffic caused | 1 evaluator job, succeeded | 1 evaluator job, succeeded |
| L12 Job results | Feedback written back | 1 row | 1 row |
| L13 Metrics | Orrery's own count | 7 accepted | 8 accepted |
| L14 Replay | Rebuilt from the archive | Every read equal | Every read equal |
| L15 Logs | What the server wrote | Nothing to report | Nothing to report |

What came out: orrery shows the real run as `claude-code` with the three calls and three
tools under it and the model's sentence as its output, and the mock as `pipeline` with
`fake-llm` steps and `echo ok`. The oracle fails the real run at L3, and only the real
run: orrery stored `0.0184248` where Claude's cost said `0.018424799999999998` (RL-001).
No mock could show that, because the fixtures use round numbers.

### What the differences are

| Class | Finding | Evidence | What to do |
| --- | --- | --- | --- |
| Orrery bug, since fixed | RL-001: a number changes value | Both `fix-calc` runs on Haiku failed at archive→events, before `0f73114` | Fixed: orrery keeps the wire spelling |
| Orrery bug, since fixed | RL-013: runs that tie sort in the wrong order | 12 real native cases: the same runs in another order, on Luna and Terra | Fixed: every read that orders runs compares ids by their bytes |
| Contract gap, decided | RL-003: a real exporter's model calls are not model runs | `big-output` on Luna: 55,921 tokens on the wire, 0 in model runs | Resolved by [ADR 0037](../adr/0037-producer-profiles-for-model-calls.md): producer profiles, OTLP mapping rules 7 |
| Contract gap | RL-010: a real exporter sends who you are | `user.email` read back on 68 of 68 Claude native runs, 0 of 20,945 Codex ones | Decide whether attributes may hold personal data |
| Contract gap | G2: the same number, spelled differently | `oracle-multipart` sends `1e-06`, orrery stores `1e-6`; the value is equal | Settle lexeme or value for stored payloads |
| Oracle gap | No model for most GenAI fields | Layers read `spec_gap` on OTLP, and for first-token and prices on LangSmith | Extend the live normalizer |
| Mock unrealistic | Fixtures have no time in them | 0.7 ms against 5.1 s; the oracle's runs start 1 µs apart | Use recorded durations |
| Mock unrealistic | Token counts are hundreds of times too small | 21 against 12,803 to 57,902 prompt tokens on `big-output` | Use real magnitudes |
| Mock unrealistic | No cache or reasoning fields | Nested usage details on 6 of 6 real runs, on no twin | Use a real usage object |
| Mock unrealistic | No first-token time | On all 17 Claude calls and 12 of 34 Codex calls here (217 of 220 and 204 of 396 in `field`), on no twin | Send `new_token` and `time_to_first_chunk` |
| Mock unrealistic | Cost comes from elsewhere | One session figure on Claude, orrery's price on Codex, none or a split in fixtures | Add both real cases |
| Mock unrealistic | No real model, provider, thread or labels | `model`, `provider`, `thread_id` and tags on real runs only | Copy them from the corpus |
| Mock unrealistic | Fixtures export one span at a time | 6 requests against 1; Codex batches 512 spans | Use a batch processor |
| Mock unrealistic | A real exporter speaks its own vocabulary | Over a hundred attribute names no fixture uses | Use a recorded export |
| Mock unrealistic | A real exporter sends no message content | Evaluators score every native root false: they see no output | Add such a twin, define the evaluator's answer |
| Mock unrealistic | A Codex run is not one trace | 56 to 58 traces and 1,404 to 2,219 spans per run, so about 57 jobs for one piece of work | Decide which roots a rule evaluates |
| Mock unrealistic | The oracle's generator is narrow | Three slots, no tool runs, no GenAI attributes, tokens only on one path, every span sent twice | Add variants to `TracingMachine` |
| Mock unrealistic | Failure and offload look different | Real failures are tool runs with what the tool printed, and big text is offloaded twice | Use the `big-output` corpus fixture |
| Mock unrealistic | Unicode, null and empty | Dashes, quotes, empty texts and zero tokens on real runs | Keep them in fixtures |
| Variance | The model decides how much work a run is | Same task, same model: 4 or 6 runs, 35,430 or 55,921 tokens | Assert relations, never values |
| Variance | The LangSmith SDK has two wire shapes | The same twin code went out plain and as zstd | Keep both in the corpus |

RL-002 did not fire in this comparison: no first-token time landed a microsecond early.
A `fix-calc` run on Haiku is the only kind that hit RL-001, because only Claude reports a
cost and only some sums are long doubles. RL-013 was first filed as a gap here: see
[the rule that hid it](#the-rule-that-hid-rl-013).

Limits. The `langsmith` and `otel` channels use the real SDKs, but the shape of their
trees comes from our adapters, which replay a finished run in one burst: only `native` is a
third party's own shape. Two runs per model and scenario show that values move, not how
much. The twins were written after the pilot had been read, so the guard against tuning
is mechanical: constants come from the fixtures, operations from `TracingMachine`, and
the twins were committed at `e45cf64`, before the comparison ran. L2 counted a workspace's
records at first, which holds all three channels; the numbers above take a case's own
from its ledger, where the oracle had checked each send against the archive.

### Corpus replay

Real traffic costs a model run only once. `just reality corpus prove --tag final` resent
all 54 real cases into a new, empty stack, changing only the workspace header, and no
model was called. All 54 arrived byte for byte, all 54 read back equal in every field the
public API has, offloaded payloads included, and all 54 got the same oracle verdict at
every layer. Source: `corpus/final/proof.json`.

Twenty-seven fixtures from twelve real runs are committed in
[`python/reality/corpus/`](../../python/reality/corpus/), 821 KB in all:

| Fixture | Channels | What it exercises |
| --- | --- | --- |
| `fix-calc-haiku` | `langsmith`, `otel`, `native` | Edits, RL-001's long cost, and a third party's own export |
| `fix-calc-haiku-zstd` | `langsmith` | The SDK's zstd shape, from the pilot |
| `big-output-luna` | `langsmith`, `otel` | Offload, Turkish text, a failing tool |
| `cannot-fix-terra` | `langsmith`, `otel` | A task the agent cannot finish |
| `killed-haiku` | `langsmith`, `otel`, `native` | SIGKILL in a tool: open runs, and a trace with no root on OTel |
| `killed-terra` | `langsmith`, `otel` | The same on Codex |
| `session-haiku` | `langsmith`, `otel` | Several turns: one trace each, one thread |
| `subagent-haiku` | `langsmith`, `otel`, `native` | A sub-agent nested under the tool that started it |
| `family-haiku` | `langsmith`, `otel`, `native` | A real second process joining the parent's trace, and RL-012's `{}` patch |
| `hostile-luna` | `langsmith`, `otel` | Prompt injection and markup inside a file, as data |
| `bytes-haiku` | `langsmith`, `otel` | NUL and invalid UTF-8 in a tool's output |
| `turkish-terra` | `langsmith`, `otel` | Turkish text end to end |

A scrub replaces home paths, emails, session, account and message ids with text of the
same length, so sizes and framing stay real. `just secrets` reports nothing on them, and a
test decodes every body and looks for home paths and emails. On an empty stack all 27 read
back exactly as recorded (`corpus/verify.json`). Rebuilt from the `field-linux` ledgers, the
wires and the read-back digests of all eight fixtures that follow a tag came out byte for
byte the same, and only `source_run` changed. They run in `just e2e` through
`python/reality/tests/test_corpus.py`, at no model cost. Codex's native export is left out:
it is large, and it names the tools and servers of the account that ran it.
OTLP mapping rules 7 (RL-003) changed what the four Claude Code `native` fixtures read
back, and their digests were refreshed with `corpus refresh`: their 11
`claude_code.llm_request` spans are now `llm` runs with tokens and a cost, which reach
their parents' rollups. The other 23 read back as before.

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
truth exactly, and orrery shows none of them: see RL-003, resolved since by
[ADR 0037](../adr/0037-producer-profiles-for-model-calls.md) for records of mapping
rules 7. Claude's `input_tokens` excludes cached tokens, which it reports under other
names.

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
| L9 query semantics | pass | pass | pass and gap, which was RL-013 under a wrong rule: see [below](#the-rule-that-hid-rl-013) |
| L10 aggregates | pass and gap | pass and gap | pass and gap |
| L11, L12 jobs | did not run: a tracing run schedules no jobs | same | same |
| L13 metrics | pass | pass | pass |
| L14 replay, L15 logs | did not run | same | same |

"Gap" means the only differences were in fields listed below. On the OTel and native
channels the oracle cannot see most GenAI semantics, so those layers are thin there.
Ground truth covers that channel instead. This table is as the pilot's reports read; they
were not judged again.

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
| RL-001 | Product bug, fixed by `0f73114`, proved on recorded and live real traffic | A JSON number in a payload changes value on ingest: `0.018424799999999998` is stored and served as `0.0184248`, in `inputs` and `outputs` alike. Oracle G1 and data-model 4.1 keep the wire spelling. Real costs hit this because they are sums of binary doubles; on `0.0184248`-style values it is invisible, so it shows up on some runs only. The first failing boundary was archive→events. It reached span attributes and event attributes on OTLP too (`codex.response.receive_wait_ms`, `llm.cost.total`, `dispatch_to_result_ready_ms`). In `field-linux` all 11 cases that failed on it pass those layers, and all 2,270 numbers that read differently now equal the bytes, and none of the old values does. The repro exits 0. Live in [`live-linux`](#live-linux-live-runs-on-crates-tree-a9a6d467): 7 Haiku jobs reported a long-tailed cost, and each reads back with its wire spelling on both SDK channels. | `compare/live-linux/states/*--claude-haiku-5-5--1--*.json`; `compare/field-linux/versus-field.json`: `numbers`; `compare/field/cases/fix-calc--claude-haiku-5-5--2--langsmith.json` | `python3 python/reality/repros/rl-001-json-number-digits.py <endpoint>` |
| RL-002 | Fixed by OTLP mapping rules 8 (data-model 4.1: a delay is the decimal its value spells, truncated to whole microseconds; the live oracle's P4 is the same defect), not yet rerun on real traffic; history: contract gap, low severity | `first_token_time` from `gen_ai.response.time_to_first_chunk` lands one microsecond early when the double is just below the stated value: 1.001 s is stored as 1,000,999 µs. Data-model 4.1 says start plus seconds and names no rounding, so truncating breaks no rule, and the "containing microsecond" rule of 3.1 covers timestamp inputs, not this attribute. The double is our own: `adapters.py` divides integer microseconds by 1,000,000, and no real exporter here was seen sending this attribute. The repro still exits 1 on the stack `field-linux` ran on. Still 5 OTel facts in `field-linux`, all first-token times on Haiku, each 1 µs early, the same 5 as in `field`. Still there live: 2 OTel facts in `live-linux`, on `burst` on Haiku and on Terra. | `compare/live-linux/cases/burst--gpt-6.1-terra--1--otel.json`: `ground_truth_mismatches`; `comparison-otel.json` of `fix-calc-gpt-6-luna` and `big-output-claude-haiku-5-5`; `compare/field-linux/cases/turkish--claude-haiku-5-5--2--otel.json` | `python3 python/reality/repros/rl-002-first-token-microsecond.py <endpoint>` |
| RL-003 | Contract gap, resolved by [ADR 0037](../adr/0037-producer-profiles-for-model-calls.md), proved on recorded and live real traffic | A native span that reports a model call but has no `gen_ai.operation.name` was a `chain`, so its tokens reached no rollup. Codex's `handle_responses` sends `gen_ai.usage.*`; Claude's `claude_code.llm_request` sends `gen_ai.system` and `gen_ai.request.model` with tokens in `input_tokens`, `output_tokens`, `cache_read_tokens` and `cache_creation_tokens`. This followed the last run-type rule of data-model 4.2 (rule 7 under mapping rules 5 and 6; first written here as rule 6), so it was not a bug against the contract. A user still saw zero tokens for a real run. Decided: from OTLP mapping rules 7 a producer table (data-model 4.2 rule 7) makes a span `llm` when its scope is `com.anthropic.claude_code.tracing` with `span.type` `llm_request`, or when `codex.usage.total_tokens` holds a count, and section 9 reads Claude's input as the checked sum of its three input counts. A generic rule (usage, or a model with a provider) was rejected: it would double count pydantic-ai 1.0's `agent run` and ADK's legacy `call_llm`, which are right today. Records of earlier rules replay as they were. Proved in [`field-rl003`](#field-rl003-the-same-bytes-on-crates-tree-a9a6d467), a replay of `field-linux`'s bytes with no model call: native model runs went from 0 to 219 on Haiku and 195 each on Luna and Terra, and every stored token equals the wire. Live in [`live-linux`](#live-linux-live-runs-on-crates-tree-a9a6d467): 52 native model runs on Haiku, 43 on Luna and 40 on Terra, and each model's stored tokens equal the wire. Two Codex runs that did call a model have no model run: `kill-in-tool` on Luna and `term-in-tool` on Terra were killed in a tool before Codex exported its usage span, so the wire holds no token of a call the CLI's stream reports (13,813 and 14,442 prompt tokens), and a user sees none, as in `field-rl003`. | `compare/live-linux/cases/*--native.json`: `native`; native table above; `compare/field-rl003/cases/*--native.json`: `native`; `compare/field-rl003/versus-field-linux.json`; `crates/orrery-ingest/fixtures/otlp/claude-code.json`, `codex.json` | any `native` channel; `otlp::fixtures::claude_code_model_calls_are_model_runs_by_profile` |
| RL-004 | Oracle coverage gap | The oracle's live decoder refuses the real SDK's streamed zstd frames, which declare no content size. `recorder.operations_of` decompresses first, and the oracle is unchanged. | `python/reality/tests/test_recorder.py` | offline test |
| RL-005 | Observation | `total_cost_usd` is not a Haiku price. The CLI warns `unrecognized_model` and reports `costBasis: unknown`, and the pilot's 0.0185334 equals 4 and 20 USD per million with a 0.2 cache read and an 8 one-hour cache write, exactly. With the cost removed, orrery's price for the same tokens is 0.00042867, which equals its seed row exactly. Orrery's arithmetic is right, and the two figures are not comparable. | `runs/pilot-final-fix-calc-claude-haiku-5-5/resend-*/comparison-langsmith.json` | `just reality resend <run_id> --drop-cost` |
| RL-006 | Observation | By data-model 4.1, a tool result that is JSON text is parsed on the OTLP path: a tool that printed `5\n` reads back as the number 5. The original stays in span attributes. The comparison expects this. | `compare.otlp_payload` | offline test |

| RL-007 | Observation | A bridged call's `prompt_tokens` is the CLI's whole request, its own system prompt included: `Reply with the word OK.` reports 561 on Haiku, 17,445 on Luna and 18,070 on Terra. Orrery's prices on these calls are its price table applied to those tokens. Nothing was billed: the runs are on subscription plans, and `credits.balance` did not change. | `evaluation/final2/report.json` | `just reality evaluate` |
| RL-008 | Observation | With a field named `task_done`, Luna answered `"No; ..."` beside `"task_done": true` on two rule jobs and one dry run. Orrery stored what the model said, which the ledger confirms. Renamed `agent_finished`, with a description, it scored 6 of 6 in `try3` and `final2`. Orrery has no check of a comment against a score, and none is claimed. | `evaluation/try1/report.json`; `runs/bridge-eval-try1-*/bridge-response.json` | `just reality evaluate` |
| RL-009 | Observation | The same prompt with the same answer reported 18,206 and then 18,204 prompt tokens, so a digest alone cannot tie a stored call to its CLI run. The check prefers exact tokens and lets each record back one call. | `evaluation/try2/checks.json` | offline test |
| RL-010 | Contract gap, decided | Claude's native export puts `user.email`, `user.id`, `user.account_id`, `user.account_uuid` and `organization.id` on every span. Orrery keeps span attributes as they arrive, so `GET /api/v1/runs/{id}` returns them. No contract text covers personal data in attributes. Since decided by [ADR 0034](../adr/0034-personal-data-redaction-and-erasure.md) (data-model 4.4): in `field-rl003` `user.email`, `user.account_id` and `user.account_uuid` are removed from all 736 native spans that carry them, and `user.id` and `organization.id`, kept by default, are still stored. | `compare/final/states/*--claude-haiku-5-5--*--native.json` | any Claude `native` channel |
| RL-011 | Observation | The LangSmith SDK enables compression in a background thread once `/info` has answered. An operation queued earlier goes out as plain multipart with create and update merged, a later one as zstd with both separate. Our adapters send a finished run in one burst, so the real channel is nearly always plain. | `pilot-final-fix-calc-claude-haiku-5-5/ledger-langsmith.jsonl`, `compare/final/twins/*--e2e-langsmith/` | `just reality compare` |
| RL-012 | Contract gap, fixed by `635e3d0` and `0806651`, proved on real traffic | A `RunTree` with no metadata of its own posts `extra.metadata.revision_id` and `extra.runtime`, then patches with `extra: {}`. Orrery replaced `extra` as a whole, as data-model 5.3 said, and kept the metadata map in step, so the revision was gone from the merged run. The oracle set the map only when a patch named `extra.metadata`, so the two disagreed, and the contract's reason, that SDKs send full values on every patch, is not true of the real SDK. Decided: on a LangSmith patch an empty `extra` provides nothing (mapping rules 5, langsmith-compat 4.2), and every provided `extra` sets the map, which the oracle now reads too. | Before: `compare/field-linux/cases/parent-child--claude-haiku-5-5--1--langsmith.json`: `L5 V1 runs_merged: /metadata/revision_id`, on all 6 `parent-child` cases on the LangSmith channel, the only oracle failures at L3, L5 and L6 in `field-linux`. After: `compare/rl012-*` and `runs/compare-rl012-*`, [below](#rl-012-on-real-traffic) | `campaign-reverify --from field-linux --tag <new> --scenarios parent-child`; `python/e2e/tests/test_acceptance_sdk_empty_extra.py` |
| RL-013 | Product bug, fixed, proved on recorded and live real traffic | Runs that tie on `start_time` sort in ClickHouse's UUID order, which compares 64-bit halves, not in the ids' order. An agent's model call and the tool it asked for arrive on one stream line, so real runs tie, and fixtures never do. Data-model 6 says `(start_time, run_id)`, and 5.2 warns of this for `event_id`. It reaches a third party's own export too: on Codex's native channel, spans of one microsecond tie. Live in [`live-linux`](#live-linux-live-runs-on-crates-tree-a9a6d467): runs tie in 23 native cases on all three models and in the 6 SDK cases of `subagent`, and L9 passes on all 122 real cases. | `compare/field-linux/rejudge.json`: 101 real cases, 5 `subagent` on LangSmith and 96 native on Luna and Terra, in 148 native checks (`D3/D4 native query all` on 96 cases, `roots` on 52). In each the same runs came back in another order, and all 527 misplaced positions tie on `start_time`. A rule of ours filed the 96 as a gap until `campaign-rejudge` | `python3 python/reality/repros/rl-013-uuid-tie-order.py <endpoint>` |
| RL-015 | Contract gap, decided by K6 ([ADR 0041](../adr/0041-runs-whose-parent-never-arrived.md)), proved on recorded real traffic | An OTel SDK exports a span when it ends, so a killed agent's root never leaves the process, while its finished children did. By data-model 8 a run is a root when it has no parent id, so these runs are nobody's root: the root-only runs table lists none of them, no thread has them and no rule reaches them, although they are stored and a query for all runs finds them. | `compare/field-linux/cases/kill-in-tool--claude-haiku-5-5--1--otel.json`: `L9.search.roots` is 0. Unchanged in `field-linux` and live in `live-linux` (31 report rows on the killed scenarios) | `kill-in-tool` and `term-in-tool` on the OTel and native channels |
| RL-016 | Oracle coverage gap | The oracle's `stored` compares JSON semantically, so it respells an `error` it reads back when the text happens to be JSON, and leaves its prediction, a plain string, as it is. A failed Codex `file_change` is such a text, so L7 failed on a run orrery had right: orrery keeps the bytes, before and after the fix pass. `predict.py` reports it as a gap only when the two are the same JSON, and the oracle is unchanged. | `runs/pilot-linux1-fix-calc-gpt-6.1-terra/oracle-langsmith.json`: `L7 V1/D2 detail: /error` | `test_an_error_that_is_json_text_keeps_its_bytes` |
| RL-017 | Observation | A trace read has a ClickHouse deadline of 2.7 s, and orrery answers 503 past it. Mutation testing filled this host twice during `field-linux`, at a load of 50 and above, so reads of a run and of the runs table were refused. Nothing was lost and a second try answers. It reached no result: the check now asks again and writes every wait to `stack/read-retries.jsonl`. These are the 70 warnings of `compare/field-linux/logs.json`, all at 04:12-04:14 on 2026-11-07: 24 `the trace store is unavailable`, 22 slow statements, 19 `reading a run failed` and 5 slow connection acquires. Whether a read may fail on a busy host at that deadline is a question for the stack's sizing, not a bug against the contract. | `compare/field-linux/incidents/*-verify-503.txt`, `compare/field-linux/logs.json` | a read under a host at full load |
| RL-018 | Harness, fixed by `a4e678d` | Codex reports a refused WebSocket as an error event, falls back to HTTPS and finishes the turn. The driver took that for a failed run, so 20 of the 330 bridged judge calls of `field-linux` answered 502 although each had an answer, and orrery's retry judged them. The message was `403 Forbidden` from `chatgpt.com`, not a rate or usage limit. A live run with such a drop would have counted as failed. | `bridge.jsonl`, label `campaign-field-linux`; `runs/bridge-campaign-field-linux-0061/stream.jsonl` | `test_a_dropped_websocket_is_not_a_failed_run` |
| RL-019 | Contract gap, open | Codex's usage span names no model and lasts as long as its stream handler. Over the 550 distinct usage spans of the native ledgers under `target/real-llm`, the median duration is 19.7 ms, against 1,696 ms for the 546 `try_run_sampling_request` spans that hold `model`. So a Codex model run of mapping rules 7 has tokens, but no model, no cost and a handler-length latency. Taking the model from the parent at ingest is rejected: the parent span is exported after its child. Open: an upstream attribute, or attribution at read time. Confirmed live in `live-linux`: all 83 Codex native model runs have tokens and none has a model or a cost; their median latency is 12.2 ms on Luna and 8.0 ms on Terra, against 964 ms for Haiku's. | native ledgers, distinct spans by trace and span id; `compare/live-linux/states/*--gpt-*--native.json` | any Codex `native` channel |
| RL-020 | Contract gap, documented | Claude Code's cache writes carry no lifetime: no span attribute names a TTL or a cost. The CLI's stream records show 0 five-minute and 223,780 one-hour cache-write tokens over 129 result records, ledger copies included (213,483 over 116 distinct sessions). Anthropic charges a one-hour write at 2 times input and a five-minute one at 1.25, and a price row has one `cache_creation` price (the Haiku seed row's is 1.25 times input), so orrery's cost of such a call can read low. Data-model 9 says so, and a workspace price row can set another price. The share is of this subscription corpus only. The same live in `live-linux`: 0 five-minute and 39,218 one-hour tokens over 21 result records. | `runs/*claude*/stream.jsonl`, `result` records, `usage.cache_creation` | any Claude `native` channel |
| RL-021 | Harness, open, low severity | The report's RL-003 rule (`findings.no_model_runs`) files any real native side with no model run and no rolled-up token as RL-003, without asking whether the wire held a model call. In `live-linux` it filed 29 rows of the 2 Codex `kill-in-model` cases, whose processes were killed before any model call, as the decided contract gap: harmless there. A row covers a scenario on every model, so it files only when no model's real side has a model run; the Luna `kill-in-tool` and Terra `term-in-tool` cases, which have none (RL-003 above), were not filed because the other models' runs had one. It would also file an RL-003 regression, tokens on the wire and none stored, as that gap and not as an orrery bug, so the report alone could not catch one; the case's `native` summary, which sets stored tokens against the wire, still would. | `reports/live-linux.json`: finding `RL-003`, scenario `kill-in-model` only | `orrery-reality report --tag live-linux` |
| RL-022 | Observation | No tester model writes `big-answer`'s 9,000 lines. Haiku answers in 1,491 bytes, Luna in 19 output tokens and Terra in 123 to 142, the same on the Mac twice and live once, so a final answer past 64 KiB has never come from a real model here. Offloaded tool output has (`big-output`, `shell-big`). | `runs/compare-live-linux-big-answer-*-1/ground-truth.json`, `runs/compare-field-big-answer-*/capture.json` | `campaign --scenarios big-answer` |

G2, the oracle-multipart twin's `1e-06` read back as `1e-6`, no longer appears: all 40
`oracle-multipart` cases that failed on it in `field` pass L3 and L5 in `field-linux`, so a
stored payload keeps the spelling. The decision it asked for is taken by `0f73114`.

RL-001 is an ordinary regression in `python/reality/tests/test_regressions.py`, passing
against a stack built from the merge of `5ba61bf`. RL-002 is still a strict xfail there,
confirmed on the stack `field-linux` ran on, and RL-013 was one on that stack. `field-linux`,
the evaluator path and the framework runs found no new product bug, but RL-013 is far wider
than it was reported.

RL-013 is fixed since: data-model 6 now names every read the order decides, and
`crates/orrery-storage/tests/run_order.rs` holds each of them with runs that tie. Its
regression and its repro pass against a stack built from that fix. `field-rl003` replayed the
recorded bytes through it: all 101 cases that failed L9 in `field-linux` pass, and no L9 check
of any real case fails ([below](#field-rl003-the-same-bytes-on-crates-tree-a9a6d467)). The
live rerun read new traffic through it: in
[`live-linux`](#live-linux-live-runs-on-crates-tree-a9a6d467) runs tie on `start_time` in 29
real cases, on every model, and L9 passes on all 122.

### RL-012 on real traffic

RL-012 is fixed since: on a LangSmith patch, mapping rules 5 read `extra: {}` as not provided
([langsmith-compat 4.2](../contracts/langsmith-compat.md#42-the-run-operation-wire-fields)),
and the oracle reads the same rules. `campaign-reverify --scenarios parent-child` resent the
`parent-child` jobs of the five campaigns whose ledgers hold such a patch into stacks built
from `707a2c1`, at no model cost. Every send equalled its source ledger but for the workspace
header (`wire_changes` is empty in each `capture-index.json`).

| Campaign | Jobs | LangSmith channel before | After |
| --- | ---: | --- | --- |
| `field-linux` | 6 | 6 fail L3, L5 and L6 | none fails |
| `field` | 6 | 3 fail L3, L5 and L6; the 3 second repeats were never verified | none fails |
| `rv-dev` | 6 | 6 fail L3, L5 and L6 | none fails |
| `smoke3` | 2 | 2 fail L3, L5, L6 and L9 | none fails |
| `smoke4` | 3 | 3 fail L3, L5 and L6 | none fails |

Each failure named `/metadata_set` at L3 and `/metadata/revision_id` at L5 and L6. Now no
layer of any of the 23 jobs fails, on any channel: at L3, L5 and L6 the LangSmith reports pass
or name only the oracle's declared gaps, `first_token_time` and the prices. L9 also went from
fail or gap to pass on 9 reports, 7 of them native; the tree holds RL-013's fix too, and
RL-012 does not reach L9. No other layer changed. Sources: `compare/rl012-<campaign>/` and
`runs/compare-rl012-<campaign>-parent-child-*/oracle-*.json`. The committed `family-haiku`
fixture reads back the fixed root. The stored reports predate the fix, and `findings.py` no
longer files these failures as RL-012, so a rejudge of a stored campaign lists them as
unexplained.

## Field campaign

`just reality campaign --tag field` at `40a6dd0`, before the fix pass: 43 scenarios on three
models, twice, on the Mac. Of its 258 jobs in `runs/compare-field-*/capture.json`, 256
captured and 2 were refused (`RunRejected`).

**22 jobs were never verified on their original stack.** `compare/field/campaign.log` has
236 `verified` lines. The other 22 are the 2 refused, the 6 `kill-in-model` jobs, whose
verification failed on a missing ledger (a harness bug, since fixed), and 14 heavy jobs of
the second repeat that were still in the queue when the Mac stopped: `burst`, `parent-child`,
`subagent` and `two-agents` on each model, and `turns-edit` on Luna and Terra. 235 jobs have
a `verified.json`, two of the logged ones have none, and one has one with no log line.
`campaign-finish` did not run there, so `field` has no judge verdicts, no L11, L12, L14 or L15
and no report. That stack's data did not move, and `compare/field` is kept as it was.

### `field-linux`: a byte replay on crates tree `058a887`

**`field-linux` is a byte replay of real traffic, not new model runs. It says what the
product at crates tree `058a887` does with what the models really sent. That tree has
RL-001's fix and is older than `feat/langsmith-parity`, which has since changed
`orrery-blob`, `orrery-core`, `orrery-ingest` and `orrery-server`, so nothing here speaks for
a newer tree until the replay, which costs no model call, runs on it. It says nothing new
about the models, and the live rerun on Linux is still pending.**

`campaign-reverify --from field --tag field-linux` built a new stack from that tree
(jobs resent at `aa9fb6a`) and resent all 258 jobs in capture order,
native, then LangSmith, then OTel, each in its own metric window. The 2 refused jobs stay
refused, and the 256 others went out as 1,580 sends and 122 MB. The workspace header is the
only thing that changed: projects keep their ids and every other part of every send equals
the source ledger, with no exception (`capture-index.json`: `wire_changes` is empty). `GET
/langsmith/info` was not resent. All 256 were verified, so 20 of the 22 jobs above were
verified as whole jobs for the first time here. The 2 refused have nothing to verify.

| Model | Jobs | Runs | Model calls | Tool calls | Tools failed | Prompt tokens | Output tokens | As expected | Not asserted |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `claude-haiku-5-5` | 86, 2 refused | 108 | 220 | 146 | 31 | 808,367 | 28,172 | 57 of 62 | 38 |
| `gpt-6-luna` | 86 | 110 | 198 | 82 | 13 | 3,526,896 | 7,841 | 50 of 62 | 40 |
| `gpt-6.1-terra` | 86 | 110 | 198 | 85 | 12 | 3,647,120 | 8,542 | 58 of 62 | 40 |

Model calls include sub-agents' and tool calls do not, because the CLI's own total leaves
them out: with them Luna has 84 and Terra 87. Twelve of the 43 scenarios look for nothing
in the answer or the sandbox, such as `burst`, `kill-in-tool` and `bad-schema`, so nothing
could come out wrong there: those runs are "not asserted", and a run of them that ended on
an API error or with no call at all says nothing either way. The last column counts them.

These are the Mac's runs, Codex 0.166.0-alpha.6 among them, which is also why no Linux
sandbox stood in their way. The parsers and the streams never disagreed.

Two tool calls named a path outside their sandbox: on `shell-big`, repeats 1 and 2, Haiku's
Bash read the overflow file the CLI itself wrote under `~/.claude/projects/`, and it worked.
The contents are the run's own output. A sandbox here is where a run starts and writes, and
nothing stops such a read. This is what the calls named, `tools.outside_sandbox` in
`compare/field-linux/summary.json`, and a script could reach further without naming it. The
older check only looked for this repository's own path and missed these.

Ground truth: 11,272 of 11,272 facts on the LangSmith channel, 11,169 of 11,174 on OTel, the
five being RL-002. Those counts leave out the 416 rows that state orrery's own cost where the
CLI reports none, because such a row cannot disagree. A Codex call's model fact is a round
trip of the model we asked for, so it cannot show a wrong model: the check for that is the
driver's, which read each session's rollout, and the model named in the native exports.

Status per layer over the 760 real cases, one count per case. `gap` is the oracle's
`spec_gap`: the only differences were in fields it has no model for. `unchecked` means it
had nothing to check there. L11, L12, L14 and L15 come from a code evaluator, `orrery replay`
and the server log.

| Layer | LangSmith (256) | OTel (250) | Native (254) |
| --- | --- | --- | --- |
| L0 wire, L1 answer, L2 archive | 256 pass | 250 pass | 254 pass |
| L3 stored rows | 8 pass, 242 gap, **6 fail** | 250 gap | 254 gap |
| L4 blobs | 10 pass, 246 unchecked | 250 unchecked | 254 unchecked |
| L5 merged state | 220 pass, 30 gap, **6 fail** | 250 gap | 254 gap |
| L6 orrery API | 8 pass, 242 gap, **6 fail** | 250 gap | 168 pass, 86 gap |
| L7 LangSmith API | 8 pass, 248 gap | 250 gap | 5 pass, 249 gap |
| L8 trace tree | 57 pass, 199 gap | 250 gap | 239 pass, 15 gap |
| L9 search | 251 pass, **5 fail** | 250 pass | 158 pass, **96 fail** |
| L10 totals | 8 pass, 248 gap | 250 gap | 44 pass, 210 gap |
| L11 jobs, L12 results | 256 pass | 250 pass | 254 pass |
| L13 metrics | 256 pass | 250 pass | 254 pass |
| L14 replay | 256 pass | 250 pass | 254 pass |
| L15 logs, per case | 256 unchecked | 250 unchecked | 254 unchecked |

The 6 failures at L3, L5 and L6 are RL-012, and the 101 at L9 are RL-013. Nothing else failed
on any layer of any real case. 12,887 evaluator jobs ran on real cases, all succeeded, each
with one feedback row. `orrery replay` rebuilt all 471 workspaces, and every read compared
equal: 289,079 runs listed on real cases, with details read for up to 200 runs of a case,
37,642 in all.

L15 is unchecked per case because no case's window held a line: the server logs nothing per
request at INFO, and those windows are the sends alone. The check that counts
is the campaign's, `compare/field-linux/logs.json`: 19,050 server lines and 26,853 worker
lines from the first send to the end, jobs and reads included. It holds no error and no
payload text, and 70 warnings, which are RL-017.

##### The rule that hid RL-013

This report first said the 5 `subagent` cases were the only L9 failures, and that native L9
was 158 pass and 96 gap. That was wrong. `predict.py` held the empty field in its OTLP gap
table, meant for thread membership, and a position in a list of ids names no field, so any
list that differed passed for a gap. A 500 or a lost archive on an OTLP channel could not
have failed either, though none occurred. The rule now keeps those as failures, and
`campaign-rejudge` at `404f00c` judged the stored reports again, with no stack and no model:
148 checks on 96 native cases went from gap to fail, and the old reports are under
`compare/field-linux/rejudge/before/`. In `final` it was 18 checks on 12 native cases. Source:
`compare/*/rejudge.json`.

#### What moved since `field`

`campaign-versus` set the 741 real and 215 mock cases both campaigns have side by side:
`compare/field-linux/versus-field.json`. The real ones hold the same bytes, so whatever moved
was not the model. Every difference has a cause, and none is left unexplained.

| What | Real cases | Why |
| --- | --- | --- |
| L0, L1 status, L2, L4, L8, L13 | 741 of 741 the same | Nothing moved |
| L9 | 650 the same, 91 moved from gap to fail | **Our rule was wrong**, see [above](#the-rule-that-hid-rl-013): `field` is kept as it was and still reads gap. The answers did not move: all 235 native cases with a `field` report returned the same ids in the same order (`compare/field-linux/l9-against-field.json`) |
| L3, L5, L6, L7 | 730 the same, 11 went from fail to gap | **Product fix: RL-001.** All 11 are Haiku, on the LangSmith channel. One, `subagent` repeat 2, still fails L9 on RL-013 |
| L10 | 715 the same, 26 moved between pass and gap | Product change: `d46c7e9` replaced `quantileDeterministic`, so the last digit of a percentile moved, and the oracle lists those fields as gaps. In the 24 whose `field` oracle report still exists, a percentile is all that moved. Two replays of the same bytes give the same digits, so this is not the replay |
| 2,270 numbers read back | All 2,270 new values are on the wire, none of the old ones is | **Product fix: RL-001**, which reached span and event attributes too |
| Trace reads | 3 fields more on every node | Product addition: `2351563` exposes cycle repairs |
| L1 median answer time | Moved on 740 cases | **The replay itself:** another machine, under other load, sending one request at a time |
| L11, L12, L14, L15 | No value in `field` | `field` never measured them |

The mock side moved too, for two reasons: twins are generated again, so their ids, times and
SDK environment differ, and all 40 `oracle-multipart` cases that failed on a number's spelling
pass now (G2 above). The 19 real cases `field` never reached have no comparison: they are
`parent-child` repeat 2 on every channel, the native channel of `kill-in-model` on Luna and
Terra, and of repeat 2 of `burst`, `turns-edit` and `two-agents` on them.

So RL-001 is proved fixed on real traffic. RL-002, RL-012, RL-013 and RL-015 did not change
in this replay, though RL-013 reaches 101 cases and not the 5 first reported. The replay found no new product
bug. It also could not have found one in how orrery takes
concurrent sends: a replay sends one at a time, so it keeps a recording's order and not its
pauses.

#### Mock against real

Mock and real differ in 52,597 places over 387 twin cases and 760 real ones, and
`findings.py` classifies all of them. Source: `reports/field-linux.html`.

| Class | Findings | Differences |
| --- | ---: | ---: |
| Orrery bug | 1 | 46 |
| Oracle or contract gap | 6 | 6,312 |
| Mock unrealistic | 30 | 35,111 |
| Expected model variance | 2 | 11,128 |

The bug rows are all RL-013, and RL-001 has none left. RL-002's 20 rows are a contract gap now.
A rule speaks for a failure only by what the check said, so a real failure no rule names,
a replay that differs or a log warning would stay unclassified and fail the report, and none
did. The largest mock findings:
cost comes from different places (6,844), a real exporter speaks its own vocabulary (4,626),
the oracle's generator has three slots and no tool runs (4,314). RL-003 is 5,008 of the gaps.

The improved twins answer those findings, and this run added the shape that was missing: a
run that states no cost, which orrery prices (`realistic.CODEX`). Against the models each
twin stands for, in mock-unrealistic differences, of which cost in brackets, from `twins` in
`compare/field-linux/summary.json`. **This is in sample:** `realistic.CODEX` was written after
these runs existed and is scored on them, so the table shows what a shape answers and says
nothing of traffic it has not seen. That view of a twin and some models leaves 29 to 97 rows
per twin that no rule covers, listed there, because `findings.py` is written for the whole
comparison, and they count in none of these columns.

| Channel | Real runs | Frozen twin | Claude shape | Codex shape |
| --- | --- | ---: | ---: | ---: |
| LangSmith | Haiku | 3,577 (483) | 995 (71) | |
| LangSmith | Luna, Terra | 4,094 (1,072) | 1,758 (751) | 1,089 (84) |
| OTel | Haiku | 3,297 (510) | 1,164 (58) | |
| OTel | Luna, Terra | 3,696 (1,060) | 1,891 (778) | 1,181 (70) |

The frozen twins stay, as the record of what the old fixtures assumed. What is left on the
improved ones is what a scenario-free fixture cannot have: open runs, runs that fail before a
model, several traces at once and sub-agents. Those are what the corpus is for.

#### Judges

Luna judged Haiku, Terra judged Luna and Luna judged Terra, chosen with `--judge` for this run.
**Haiku judged nothing here**, on purpose: its remaining runs are kept for the live rerun.
Nobody judged its own work. All 310 finished roots of the LangSmith channel got a verdict,
through orrery's own `llm_judge`, the bridge and Codex 0.167.0: the first bridged calls on
this server, and the only live model calls of `field-linux`.

| Judge | Judged | Sandbox: agreed | Disagreed | Scenario only: agreed | Disagreed |
| --- | --- | ---: | ---: | ---: | ---: |
| `gpt-6-luna` | Haiku (102), Terra (104) | 138 | 2 | 64 | 2 |
| `gpt-6.1-terra` | Luna (104) | 66 | 4 | 34 | 0 |

210 of the 310 verdicts were held to what the sandbox showed. The other 100 are on scenarios
that assert nothing, so they were held only to what the scenario declares, and that agreement
is with a constant. The 8 disagreements are the judges' reading of a report, not orrery: Luna
marked `burst` false twice because Haiku wrote "Five" for "five", which is against the
scenario's word and not the sandbox's, and Terra passed three runs the sandbox failed. They
are in `compare/field-linux/judge.json`. No judge used a tool: all 330 bridged calls of this
run have an empty `tool_calls` in `bridge.jsonl`.

#### Corpus proof

`corpus prove --tag field-linux --detail-limit 200` resent all 760 real cases into a second
empty stack, at no model cost. All 760 arrived byte for byte and all 760 read back equal:
listings, trees, statistics, threads and queries whole, and details for up to 200 runs of a
case. The oracle ran on 674 and gave every layer the same verdict. It was left out on the
other 86, second repeats of more than 200 runs, to fit the time. That verdict comparison ran
under the old L9 rule, so it did not see an order, but `same_reads` did: queries are compared
whole. Source: `corpus/field-linux/proof.json`. `corpus build --tag field-linux` then gave
the same wires and digests as before, and on an empty stack all 27 fixtures read back as
recorded.

#### What the guards stopped

No budget guard stopped anything, and no rate or usage limit was met. No guard refused the
two `bad-schema` runs on Haiku either: on the Mac the CLI itself rejected the argument
(`Error: --json-schema is not a valid JSON Schema`) and exited with an empty stream. That
is a real outcome of this scenario on Haiku. The driver then reported the missing `init`
as a failed subscription check, and it now says what happened. The runs sent nothing, so a
replay has nothing to send. The Codex sandbox guard refused nothing here, since no tester
ran.

Two things that were no guard stopped the work, and each is fixed:

- A read past its deadline (RL-017) failed verification on this busy host, and an httpx error
  cannot be unpickled, so one job's 503 failed every job behind it. Verification went on
  from where it stood, and checks now ask again. No retry was needed after that.
- `corpus prove` stopped on a port a client's source port took between probe and bind. The
  recorder now takes the next one, and a proof keeps its rows.

### `field-rl003`: the same bytes on crates tree `a9a6d467`

**Again a byte replay, not new model runs.** `campaign-reverify --from field-linux --tag
field-rl003` built an empty stack from crates tree `a9a6d467` (jobs resent at `9509804`)
and resent all 258 jobs of `field-linux` in capture order. The 2 refused jobs stayed
refused, and the 256 others were resent and verified. Every send equals its source ledger
but for the workspace header (`capture-index.json`: `wire_changes` is empty). Before it, the
oracle could not predict the OTel or native channel at all: since `49730ed` it refuses an
OTLP attribute it does not declare, and every one of the 287,812 OTLP operations of
`field-linux` carried one. `96b2751` declares the GenAI names the contract reads, and
`9509804` drops the names no rule of data-model reads before the oracle sees them; with
both, none of the 287,812 is refused (`rl003-proof/dry-run/`: the sources of `8490d9b`
refuse all 287,812, those of `9edbe93` none, each run exiting 0). `c6cebd9` lets
`corpus prove` take a replay that `campaign-finish` never closed.

`campaign-finish` did not run: its judges are model runs, and this replay spends none. So
L11, L12, L14 and L15 have no value here, and there are no judge verdicts. The ledger did
not move: the same 2,263 lines before and after.

| Layer | LangSmith (256) | OTel (250) | Native (254) |
| --- | --- | --- | --- |
| L0 wire, L1 answer, L2 archive | 256 pass | 250 pass | 254 pass |
| L3 stored rows | 8 pass, 248 gap | 250 gap | 254 gap |
| L4 blobs | 10 pass, 246 unchecked | 10 pass, 240 unchecked | 254 unchecked |
| L5 merged state | 256 pass | 250 gap | 254 gap |
| L6 orrery API | 8 pass, 248 gap | 250 gap | 172 pass, 82 gap |
| L7 LangSmith API | 8 pass, 248 gap | 250 gap | 5 pass, 249 gap |
| L8 trace tree | 88 pass, 168 gap | 250 gap | 172 pass, 82 gap |
| L9 search | 256 pass | 250 pass | 254 pass |
| L10 totals | 8 pass, 248 gap | 250 gap | 168 pass, 86 gap |
| L13 metrics | 256 pass | 250 pass | 254 pass |
| L11, L12, L14, L15 | not run | not run | not run |

**No layer of any real case fails.** Ground truth: 11,272 of 11,272 facts on the LangSmith
channel and 11,169 of 11,174 on OTel, the same as `field-linux`, the five being RL-002.

On the OTel channel the oracle now models run types, token rollups, model, provider,
inputs, outputs, metadata, `extra` and thread. `predict.py` holds run types and token
rollups to the contract since `4d63036` and the others since `c3b6c77`, which changes no
verdict of this replay or of `live-linux`: neither has a gap on any of those fields. In
`field-linux` those fields were excused as gaps: 4,923 times for `run_type`, 2,674 for
`total_tokens`, 1,559 for `inputs`, 1,534 for `outputs`, 4,042 each for `metadata` and
`extra`, 322 each for `model` and `provider` and 310 for `thread_id`. Here none of them is a gap, and none fails: the product
and the contract agree on all 250 cases, the 50 calls whose `gen_ai.input.messages` is an
empty list included. What remains a gap on OTel is the raw attributes, costs, first-token
times, the error family, quantiles and `usage_details`. The OTel L4 checks of the 10
`big-output` cases pass: the oracle now predicts the offloaded GenAI payloads. Source:
`compare/field-rl003/cases/*.json`, `oracle.coverage_gaps`.

What moved against `field-linux`, from `compare/field-rl003/versus-field-linux.json` over
the 760 real cases both have:

| Finding | `field-linux` | `field-rl003` |
| --- | --- | --- |
| RL-003, Haiku native | 0 model runs; 0 prompt and 0 output tokens stored | 219 model runs in 82 of 82 cases; 810,270 prompt and 28,505 output tokens stored, equal to the wire |
| RL-003, Luna native | 0 model runs; 0 tokens stored of 3,474,435 and 7,708 on the wire | 195 model runs in 80 of 86 cases; 3,474,435 and 7,708 stored |
| RL-003, Terra native | 0 model runs; 0 tokens stored of 3,592,753 and 8,294 on the wire | 195 model runs in 80 of 86 cases; 3,592,753 and 8,294 stored |
| RL-001 | no failure left | no failure; 41 numbers read differently on OTel, all 41 new values are on the wire and none of the old |
| RL-002 | 5 OTel facts, each 1 µs early | the same 5 |
| RL-012 | 6 LangSmith cases fail L3, L5 and L6 | none fails: the fix was proved on these jobs before, now on the whole campaign |
| RL-013 | 101 cases fail L9: 5 LangSmith, 96 native | none fails |

`field-linux` counted Claude's native wire prompt as `input_tokens` alone, 440 tokens over its
82 cases; the harness has since added the cache counts, so the wire reads 810,270. The 6 Codex native cases
without a model run are the 2 `bad-schema` and 2 `kill-in-model` runs, `kill-in-tool`
repeat 2 and `term-in-tool` repeat 1, which exported no usage span. 609 runs changed their
type from `chain` to `llm` on the run reads (219 Claude, 390 Codex), and their rollups,
costs and project and thread totals followed.

New differences, none of them a failure:

- Claude Code's `user.email`, `user.account_id` and `user.account_uuid` are no longer stored
  on the 736 native spans that carry them: data-model 4.4 removes them by default and lists
  them under `attributes.redacted` (RL-010's question, decided by
  [ADR 0034](../adr/0034-personal-data-redaction-and-erasure.md)).
- Trace reads carry `head_run_id`, `remote_parent` and `root_state` (13,009 trees), and
  project statistics and threads carry the rootless counts of data-model 5.7.
- L8 moved from pass to gap on 67 Claude native cases: their model runs are now priced, and
  the oracle applies no price table. L10 moved from gap to pass on 155 cases and back on 31.

`campaign-versus` exits 1: 78,892 differences in 60 keys have no cause in `versus.CAUSES`.
They are RL-003's and RL-013's effects above, the new trace and rootless fields, and 760 each
on `/listed` and `/details_read`, which the tool compares on the source side only: a source
that is itself a replay holds them, and `field` did not. No row was added to the table here.

**Corpus proof.** `corpus prove --tag field-rl003 --detail-limit 200` resent all
760 real cases into a second empty stack, at no model cost, and exits 1. All 760 arrived byte for
byte. 741 read back equal; the other 19 differ in one field only, 66 times in all:
`root_state` of a trace with no root, on 6 OTel cases of killed runs and 13 native cases, 12
of them Codex's. Data-model 5.7 makes that field `awaiting` for an hour after the trace's last
receive and `absent` after it, so it depends on when it is read. The replay sends every job
before it verifies the heavy ones, so these stored reads were taken 0.9 to 3.75 hours after
their sends: 53 of the 66 read `absent` there and 13 `awaiting`, and the proof's read of the
same bytes fell on the other side of the hour. No other field of any case differs. The
oracle ran on
674 and gave the same verdict at every layer on 674; it was left out on 86 second repeats
of more than 200 runs. Source: `corpus/field-rl003/proof.json` and `proven.jsonl`.

### `live-linux`: live runs on crates tree `a9a6d467`

**New model runs, on this Linux server.** `orrery-reality campaign --tag live-linux
--capture-only --repeats 1` at `7b2851a` (crates tree `a9a6d467`), through a release server
on the `orrery-w8` stack, on 2026-11-11 from 12:46 to 13:32 UTC. The CLIs were Claude Code
2.1.321 and Codex 0.167.0. The selection and its reasons were written to
`compare/live-linux/notes.txt` before the first run. Haiku had 24 runs left for this work, so
the campaign took 14 of the 43 scenarios, once each, chosen to reach every finding open or
fixed since the field campaign on every model: `fix-calc`, `shell-test-loop`, `subagent`,
`parent-child`, `two-agents`, `burst`, `turns-edit`, `kill-in-tool`, `term-in-tool`,
`kill-in-model`, `big-output`, `long-loop`, `shell-big` and `big-answer`. These are the
heavy scenarios the Mac never verified (sub-agents, parallel agents, a second process in the
trace, sessions, killed runs) with the reference job, the shell, the long tool loop and the
three 64 KiB scenarios. Every job sends all three channels. Then `campaign-finish` with Luna
judging Haiku and Terra, and Terra judging Luna (no Haiku judge), `campaign-improve`,
`report` and `corpus prove`.

All 42 jobs ran and none was stopped: 72 runs, turns and sibling agents counted, and 122
real cases, 42 on LangSmith, 39 on OTel and 41 native. Of the 4 channels with nothing in them, all are `kill-in-model`: its
OTel channel on each model, which exports a span when it ends, and Haiku's native channel,
killed before Claude Code exported anything.

| Model | Jobs | Runs | Model calls | Tool calls | Tools failed | Prompt tokens | Output tokens | As expected | Not asserted |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `claude-haiku-5-5` | 14 | 24 | 52 | 33 | 3 | 148,068 | 6,185 | 8 of 9 | 13 |
| `gpt-6-luna` | 14 | 24 | 44 | 20 | 0 | 634,060 | 1,477 | 8 of 9 | 13 |
| `gpt-6.1-terra` | 14 | 24 | 41 | 18 | 0 | 616,006 | 1,673 | 8 of 9 | 13 |

The one miss on each model is `big-answer`: no model printed 9,000 lines. Haiku answered in
1,491 bytes, Luna with 19 output tokens and Terra with 123, as on the Mac (RL-022). Codex
ran shell work on Linux for the first time: `shell-test-loop` fixed `calc.py` on Luna and
Terra, through 3 and 2 tool calls that did not fail, so `exec` works under the sandbox profile
of 2026-11-07. Haiku's `shell-big` Bash read the CLI's own overflow file outside its
sandbox, as on the Mac. `burst` sent eight processes at once into one project on each model:
the first concurrent real traffic on the current product, which a replay cannot give. The
parsers and the streams never disagreed. Source: `compare/live-linux/summary.json`.

Ground truth: 2,606 of 2,606 facts on the LangSmith channel and 2,543 of 2,545 on OTel, the
two being RL-002. Status per layer over the 122 real cases, one count per case:

| Layer | LangSmith (42) | OTel (39) | Native (41) |
| --- | --- | --- | --- |
| L0 wire, L1 answer, L2 archive | 42 pass | 39 pass | 41 pass |
| L3 stored rows | 2 pass, 40 gap | 39 gap | 41 gap |
| L4 blobs | 5 pass, 37 unchecked | 5 pass, 34 unchecked | 41 unchecked |
| L5 merged state | 42 pass | 39 gap | 41 gap |
| L6 orrery API | 2 pass, 40 gap | 39 gap | 28 pass, 13 gap |
| L7 LangSmith API | 2 pass, 40 gap | 39 gap | 41 gap |
| L8 trace tree | 14 pass, 28 gap | 39 gap | 28 pass, 13 gap |
| L9 search | 42 pass | 39 pass | 41 pass |
| L10 totals | 2 pass, 40 gap | 39 gap | 27 pass, 14 gap |
| L11 jobs, L12 results | 42 pass | 39 pass | 41 pass |
| L13 metrics | 42 pass | 39 pass | 41 pass |
| L14 replay | 42 pass | 39 pass | 41 pass |
| L15 logs, per case | 42 unchecked | 39 unchecked | 41 unchecked |

**No layer of any real case fails.** The same 14 scenarios' first repeats in `field-rl003`
give the same count at every layer but one (native L7: 1 pass there, 0 here); in
`field-linux` 6 of their LangSmith cases failed (`parent-child` on L3, L5 and L6 on each
model, RL-012, and `subagent` on L9 on each model, RL-013) and 21 native ones failed L9
(RL-013); `resolve-proof/evidence.json` lists them. The log of the whole campaign,
`compare/live-linux/logs.json`, holds 3,851 server and 5,588 worker lines, no warning, no error and no payload text. The
code evaluator's 2,667 jobs on real cases all succeeded, each with one feedback row, and
`orrery replay` rebuilt every workspace: all 122 cases read back equal, 52,888 runs listed
and 6,382 read in detail.

| Finding | On live traffic |
| --- | --- |
| RL-001 | Holds. 7 Haiku jobs reported a cost with a long tail, such as `0.0004974000000000001`; on both SDK channels each reads back with the wire spelling in `outputs`, `usage_details` and `llm.cost.total`. Only the `Decimal(18, 9)` cost columns hold the short value, as data-model 9 says |
| RL-002 | Still there: 2 of 2,545 OTel facts, each first-token time 1 µs early, on `burst` on Haiku and on Terra |
| RL-003 | Holds. Native model runs: Haiku 52 in 13 of 13 cases, Luna 43 in 12 of 14, Terra 40 in 12 of 14. Stored tokens equal the wire on every model: 152,587 prompt and 6,429 output on Haiku, 620,247 and 1,435 on Luna, 601,564 and 1,574 on Terra. Each Codex model has 2 cases with none: `kill-in-model`, killed before any model call, and one run killed in a tool after a model call whose usage span Codex never exported (`kill-in-tool` on Luna, `term-in-tool` on Terra: the stream reports 13,813 and 14,442 prompt tokens, the wire and orrery none). They are the difference between the summary's 44 and 41 model calls and the 43 and 40 model runs. Source: `resolve-proof/evidence.json` |
| RL-010 | `user.email` is on 0 of 169 Haiku native runs read back: redacted by data-model 4.4 |
| RL-012 | `parent-child` passes L3, L5 and L6 on the LangSmith channel on all three models |
| RL-013 | Holds. Runs tie on `start_time` in 23 native cases (8 Haiku, 7 Luna, 8 Terra) and in all 6 SDK cases of `subagent`, and L9 passes on all 122. A tie here is any two runs of a case on one `start_time`, counted by `resolve-proof/ties.py` into `resolve-proof/rl013-ties-live-linux.json`; `live-proof/rl-evidence.json` counts only siblings that tie, which is why it shows 0 native cases |
| RL-015 | Unchanged: 31 rows on the killed scenarios, roots that never arrived |
| RL-015, after K6 | The corpus's two `kill-in-tool` fixtures of `field-linux` (`killed-haiku`, `killed-terra`), resent byte for byte to a store-lane orrery with a two-second settle window: `L9.search.roots` reads 0 at once on the OTel and native channels, as the committed fixtures say, and 1 (Haiku OTel), 2 (Haiku native) and 2 (Terra OTel) once the trace is quiet, each run marked `parent_missing`; the LangSmith channel's posted root reads 1 either way. The `live-linux` raw runs were not replayed: they live under the real-LLM worktree's `target/`, which this lane does not read |
| RL-019 | Still open: all 83 Codex native model runs have tokens, none has a model or a cost, and their median latency is 12.2 ms on Luna and 8.0 ms on Terra, against 964 ms for Haiku's 52 |
| RL-020 | Still so: the 22 Haiku streams' 21 result records hold 0 five-minute and 39,218 one-hour cache-write tokens |

Sources: `compare/live-linux/cases/*.json`, `states/*.json` and `summary.json`.

**Judges.** All 63 finished roots of the LangSmith channel got a verdict through orrery's
`llm_judge` and the bridge: Luna judged Haiku (21) and Terra (21), Terra judged Luna (21).
Against the sandbox Luna agreed 21 times and disagreed once, Terra agreed 9 times and
disagreed twice; on scenarios that assert nothing they agreed 20 and 10 times. The 3
disagreements are the judges' reading of a report: `subagent` on Haiku and Luna, judged false
for showing no evidence of delegation, and `turns-edit` on Luna, for a period in the line.
Source: `compare/live-linux/judge.json`.

**Mock against real.** 17,786 differences over 126 twin cases and the 122 real ones, every
one classified (`reports/live-linux.html`, `report` exits 0):

| Class | Findings | Differences |
| --- | ---: | ---: |
| Orrery bug | 0 | 0 |
| Oracle or contract gap | 5 | 440 |
| Mock unrealistic | 29 | 14,763 |
| Expected model variance | 2 | 2,583 |

`field-linux` had one orrery bug, RL-013, with 46 differences; it has none left. The gaps are
the oracle's undeclared GenAI fields (285), RL-010's labels (91), RL-015 (31), RL-003 (29) and
RL-002 (4). The 29 RL-003 rows are the 2 Codex `kill-in-model` cases, which reached no model:
the rule files any real side without a model run as RL-003 (RL-021). The improved twins meet
traffic written after them for the first time, so this is **out of sample**: mock-unrealistic
differences, of which cost in brackets, from `twins` in `compare/live-linux/summary.json`.

| Channel | Real runs | Frozen twin | Claude shape | Codex shape |
| --- | --- | ---: | ---: | ---: |
| LangSmith | Haiku | 1,386 (175) | 630 (59) | |
| LangSmith | Luna, Terra | 1,528 (344) | 835 (251) | 625 (45) |
| OTel | Haiku | 1,260 (174) | 733 (46) | |
| OTel | Luna, Terra | 1,402 (332) | 921 (249) | 701 (31) |

**Corpus proof.** `corpus prove --tag live-linux` resent all 122 real cases into an empty
stack, at no model cost, and exits 0: all 122 arrived byte for byte, read back equal and got
the same oracle verdict at every layer. Source: `corpus/live-linux/proof.json`.

**Guards.** No guard stopped a run and no rate or usage limit was met. The 133 reservations
(22 Haiku, 66 Luna and 45 Terra, judges included) all read `credits.balance` at its baseline
of 42522.3248670000. Codex's `used_percent` read 24.0 at the first reservation and 25.0 after
it, against 2.0 at the end of `field-linux`; it is recorded and stops nothing.

## Linux server

The campaign moved from the Mac to a Linux arm64 server, where the CLIs are newer. Pilot
`linux1` at `6ee6fa0`, through a real `orrery-w8` stack, artifacts in
`runs/pilot-linux1-fix-calc-*`:

| Model | CLI | What happened |
| --- | --- | --- |
| `claude-haiku-5-5` | 2.1.319 | Finished the task: `calc.py` and `NOTES.txt` changed, 3 calls, 3 tools, `apiKeySource: none`. 56 of 56 facts on both SDK channels, no oracle failure, with a long-tailed cost in the payload |
| `gpt-6-luna` | 0.167.0 | **Exit 0, and did nothing.** No file changed: the sandbox could not start, and the model said so |
| `gpt-6.1-terra` | 0.167.0 | **Exit 0, and did nothing**, for the same reason |

Codex's sandbox on Linux is bubblewrap, and `kernel.apparmor_restrict_unprivileged_userns`
is 1 on this host, so every tool call of both models failed with `bwrap: loopback: Failed
RTM_NEWADDR: Operation not permitted`. **So no Codex tool ran in that pilot.** The driver
now refuses such a scenario before anything is reserved. A run needing no tools works:
`runs/linux-plain-gpt-6-luna` and `runs/linux-plain-gpt-6.1-terra`, `plain-fact`, 24 of 24
facts on both SDK channels, no oracle failure on any of the three.

The owner decided on 2026-11-07: `scripts/setup-codex-sandbox.sh` loads Ubuntu's stock
`bwrap-userns-restrict` profile and leaves the sysctl at 1, and `codex sandbox -- true` now
exits 0 on this host, with no model call. Codex scenarios with steps have run here since, in
[`live-linux`](#live-linux-live-runs-on-crates-tree-a9a6d467), and none of their 38 tool
calls failed. See the Sandbox section of `python/reality/README.md`.

Codex 0.167.0 also moved shell work into one `exec` tool that `--json` does not carry, and
it cannot be turned off: with `code_mode_host` disabled, every call failed
(`runs/probe-codemode-off-1`). Those calls are now read from the rollout. That was checked
on the pilot's rollouts, where Luna goes from 0 to 2 tools and Terra from 1 to 4, all
failing ones or reads the sandbox blocked. Successful ones came in `live-linux`:
`shell-test-loop` ran the test, fixed `calc.py` and ran it again on Luna and on Terra.

## Coverage gaps

Fields of real traffic the oracle has no model for. `predict.py` holds the same list
with a reason per field. The oracle was not changed to fit any result.

| Area | Gap |
| --- | --- |
| LangSmith input | `session_name`: the bridge resolves the project id itself |
| LangSmith state | `first_token_time` from `new_token` events; price-table costs; a producer cost is not quantized to `Decimal(18, 9)` |
| OTLP input | Boolean, double and array attributes a rule reads (`gen_ai.response.time_to_first_chunk`, `llm.cost.total`), span `events`, `links`, `status`, projects named outside the span. Names no rule of data-model reads (`gen_ai.response.id`, `gen_ai.tool.name`, Codex's `code.file.path`, `sandboxed` and others) reach only the raw attributes and are dropped and counted |
| OTLP state | `attributes` beyond span attributes, `error` and its family, costs and `usage_details` that come from doubles. Run types, token rollups, model, provider, GenAI inputs and outputs, thread, `metadata` and `extra` are modelled since `96b2751`; `predict.py` holds the first two to the contract since `4d63036` and the rest since `c3b6c77`, so a difference in them fails |
| Aggregates | `first_token_p50_ms`; quantiles differ in the last binary64 digit because the oracle interpolates in exact decimals and the contract names no precision |

## Did not run

- Most of the field campaign live: `live-linux` ran 14 of the 43 scenarios once each,
  because Haiku had 24 runs left for this work and the 14 took 22. Not run live on Linux:
  the `plain`, `text`, `hostile`, `refusal` and `failure` categories, the other `files` and
  `shell` scenarios, `turns-recall` and any second repeat. No finding open or fixed since
  the field campaign needed them: each of RL-001, RL-002, RL-003, RL-013, RL-019 and RL-020
  was reached on every model it can occur on (RL-019 is Codex's, RL-020 Claude's), on all
  three channels. Their bytes from the Mac are in `field-rl003`.
- A final answer past 64 KiB from a real model: no model wrote one (RL-022).
- `kill-in-model` on Haiku's native and every model's OTel channel: a process killed during
  its first model call exported nothing there, so there is nothing to verify.
- The evaluator path and the framework apps were not run again on this tree.
- `bad-schema` on Haiku, both runs: the CLI refused the schema, no traffic, nothing to replay.
- The oracle's own job, replay and log models on real traffic. L11, L12, L14 and L15 now
  have real values, from a code evaluator, `orrery replay` and the server log, and the
  oracle's report still lists them as unchecked.
- Native tool calling on subscription models, and with it the five apps above. A CLI
  runs its own tools and has no way to hand a call back to a framework.
- `max_tokens`, `temperature` and other sampling parameters: a CLI cannot honor them.
  The bridge ignores them and lists them per call in `bridge.jsonl`.
- Rule backfills, dataset-targeted rules, experiment cancel and retry, and repetitions.
- OTLP gRPC and JSON, the batch and single-run LangSmith routes: these SDKs chose
  multipart and protobuf.
- More than two runs per model and scenario.
- The rounding rule RL-002 asks the contract for, and the decisions RL-015 and RL-019 need.
- `campaign-finish` on `field-rl003`: its judges would spend model runs. Its L11, L12, L14
  and L15 and its judge verdicts are `field-linux`'s only.

## Budget

At the end of this work: 277 Haiku runs of 300, 577 Luna and 410 Terra, with the
earlier interrupted agent's run and every bridged call included. The Haiku cap counts CLI
processes, so a three-turn Claude session is one run of it, and Codex reserves each turn. The
tables above count turns as runs on both. `field-linux` spent no
Haiku run. Its judges took 221 Luna and 109 Terra runs, 20 of them the retries of RL-018, and
a trial of the path took 20 and 10. `credits.balance` stayed at its first reading of
42522.3248670000 through 1,752 readings, `used_percent` ended at 2.0, and no guard stopped
a run. No rate or usage limit was met. Source: `budget.jsonl`.

`field-rl003` and its corpus proof spent no run of any model: the ledger had the same 2,263
lines before and after, with Haiku at 255 of 300, Luna at 511, Terra at 365, the
`credits.balance` baseline of 42522.3248670000 and no stop row.

`live-linux` reserved 22 Haiku, 66 Luna and 45 Terra runs: the testers' 22 Haiku CLI
processes (24 runs in the tables, since `turns-edit`'s three turns are one process), 24
reservations on each of Luna and Terra, one per Codex process or turn, and the judges' 42
Luna and 21 Terra calls (`resolve-proof/ledger-reserve-counts.txt`). The ledger went from 2,263 to 2,529 lines, its first
2,263 unchanged, and from 255 to 277 Haiku runs of the cap, 12 still held in reserve. All 222
Codex readings of the new rows show the baseline of 42522.3248670000, no stop row was
written, and `used_percent` read 24.0 and then 25.0. Sources: `budget.jsonl`,
`compare/live-linux/summary.json`: `usage`.
