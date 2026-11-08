# Campaign B-5 admission and lab report

Status (2026-11-05): every requested framework family is admitted and runs in
the lab, and one 30-minute block passed on commit `9c7c10b`. This is the small
local profile described in [`python/lab/README.md`](../../python/lab/README.md),
not the X17 gate.

Status (2026-11-07): Pydantic AI moved to 2.66.0 on its own lock. That release
has run only against a stub provider, so it is not re-admitted yet; the other
eight families are unchanged.

## Coverage

| Family | App | Trace path |
| --- | --- | --- |
| LangChain | `langchain` | Native LangSmith callbacks |
| LangGraph | `langgraph` | Native LangSmith callbacks |
| OpenAI Agents SDK | `openai-agents` | OpenInference → OTLP/HTTP |
| LlamaIndex | `llamaindex` | OpenInference → OTLP/HTTP |
| CrewAI | `crewai` | OpenInference event listener → OTLP/HTTP |
| Pydantic AI | `pydantic-ai` | Native GenAI → OTLP/HTTP |
| smolagents | `smolagents` | OpenInference → OTLP/HTTP |
| Raw OpenTelemetry GenAI | `raw-otel` | Explicit GenAI attributes → OTLP/HTTP |
| Vercel AI SDK | `vercel` | Native telemetry → OTLP/HTTP |

OpenInference is exercised through the four instrumented apps above. No
LiteLLM package or extra is present; `check_dependencies.py` scans every lock.

## Provider chain

[ADR 0008](../adr/0008-testing-with-real-containers-and-openrouter.md) defines
OpenAI → Anthropic → OpenRouter selection. The shared implementation is
[`providers.py`](../../python/e2e/src/orrery_e2e/providers.py); Node delegates
to it through [`providers.mjs`](../../js/e2e/lib/providers.mjs). The default
OpenAI model is `gpt-4o-mini`, because `gpt-4.1-nano` answered HTTP 404
`model_not_found` with the available key.

Python e2e tests select a provider with a two-token probe at setup and stay
bound to it for the test's lifetime, so a test that runs out of credit midway
does not switch. The lab's gateway applies the chain to each call. That switch
is covered by a unit test only: no provider ran out during any run below.

Each provider was also run live for one cycle, pinned with
`ORRERY_TEST_LLM_PROVIDER`, on the last app revision:

| Provider | Model | Apps passed |
| --- | --- | --- |
| OpenAI | `gpt-4o-mini` | 9 of 9 |
| Anthropic | `claude-haiku-5-5` | 8 of 9 |
| OpenRouter | `anthropic/claude-haiku-5.5` | 8 of 9 |

`openai-agents` fails on both Claude routes before any trace is checked: the
model does not complete the handoff and lookup, so the answer misses the
fixture's status. It passed once in three Anthropic attempts and never on
OpenRouter. A block that switched to a fallback provider would report it.

## Dependency admission

The shared lab environment and its pins are in
[`pyproject.toml`](../../python/lab/pyproject.toml). OpenAI Agents 0.24.0 needs
OpenAI SDK 3.x while LlamaIndex's integration needs SDK <3, so an older Agents
release is pinned. Pydantic AI has its own lock in
[`envs/pydantic-ai`](../../python/lab/envs/pydantic-ai/pyproject.toml) for the
same conflict. It sits at 2.66.0, reconciled against a stub provider only, and
is not re-admitted until one real-model cycle passes. The PSF-2.0 and
CNRI-Python dependencies are admitted for test-only groups by
[ADR 0020](../adr/0020-test-only-license-and-fixture-exceptions.md).

CrewAI has its own lock in
[`envs/crewai`](../../python/lab/envs/crewai/pyproject.toml), since its graph
downgrades pydantic and mcp. It excludes `pdfplumber`, which keeps pypdfium2, an
unused native PDF engine, out of the lock. Nothing in CrewAI imports it at load
time; only its PDF knowledge source does, and the lab does not use that. No
license exception was added: the checker inspects the environment that results
and finds 143 distributions and no violations.
[ADR 0020](../adr/0020-test-only-license-and-fixture-exceptions.md#amendment-guarding-the-crewai-exclusion-2026-11-07)
records the reason and the guards.

## The 30-minute block

These figures predate the Pydantic AI move: the `pydantic-ai` row is 2.0.0
evidence.

```sh
scripts/lab.sh --duration 1800 --interval 30 --budget 0.10 --continue-on-error \
  --output target/lab/block-30m
```

It ran for 1,897.7 s: 24 cycles, 216 app runs, 1,780 reconciled runs and 433
provider calls, all on `openai/gpt-4o-mini`. Status: passed, with no failed app
and no alarm.

| App | Passed | Runs | Calls | Prompt tokens | Output tokens | USD |
| --- | --- | --- | --- | --- | --- | --- |
| `langchain` | 24/24 | 172 | 49 | 4,072 | 669 | 0.00101220 |
| `langgraph` | 24/24 | 120 | 48 | 1,211 | 136 | 0.00026325 |
| `openai-agents` | 24/24 | 288 | 72 | 7,368 | 921 | 0.00165780 |
| `llamaindex` | 24/24 | 576 | 24 | 3,312 | 32 | 0.00051600 |
| `pydantic-ai` | 24/24 | 96 | 48 | 4,896 | 712 | 0.00116160 |
| `smolagents` | 24/24 | 168 | 48 | 46,162 | 712 | 0.00735150 |
| `crewai` | 24/24 | 168 | 72 | 8,872 | 464 | 0.00160920 |
| `raw-otel` | 24/24 | 96 | 24 | 648 | 315 | 0.00028620 |
| `vercel` | 24/24 | 96 | 48 | 864 | 80 | 0.00017760 |
| **Total** | **216/216** | **1,780** | **433** | **77,405** | **4,041** | **0.01403535** |

USD is derived from provider-reported usage, not taken from an invoice.

Observers:

- Control runs: 216 online evaluations succeeded with one positive feedback
  each, and 216 annotation queue items were completed.
- Readiness and failed jobs: checked each cycle, all clean.
- Drift: 25 samples. No 5xx, failed ingest, rejected operation, memory budget
  rejection or writer retry. Server RSS went from 49,600 KiB to 52,720 KiB,
  peaking at 54,592 KiB. No memory budget was reserved at idle.
- Final sweep: all 1,780 runs re-read unchanged, and all 216 usage audits
  repeated with the same result.
- Secret scan: 435 files, three provider keys, no hits.
- Egress: no non-loopback connection attempt from any app.

A price row for `gpt-4o-mini` was added through the API during the block, as a
one-off probe. In the cycle compared by hand, stored root costs equalled the
gateway's usage-derived cost for the eight apps with normalized usage.

After the block the output limits rose to 128 tokens and the `openai-agents`
specialist instructions changed. That revision ran one passing cycle on OpenAI,
not a new block.

## Findings

| Id | Severity | Finding | Status |
| --- | --- | --- | --- |
| LAB-1 | Medium | Vercel AI SDK native telemetry was not normalized. All 96 Vercel runs of the block are `chain`, including model spans, with null tokens and cost and no normalized content, although the spans carry `gen_ai.usage.*`. Trace, project and stats totals therefore left out this traffic. | Fixed in `c4dde1d` (OTLP rules 5); one real Vercel cycle passes through the normalized fields, no new block ran |
| LAB-2 | Low | The default test model has no seed price, so stored cost is null for all lab traffic unless a workspace row or `orrery admin sync-prices` provides one. This follows the contract, which seeds current models. | Not a defect: the contract seeds current models, and `orrery admin sync-prices` or a workspace row prices the rest. The lab audits tokens, not cost |
| LAB-3 | Medium | `audit_dependencies.py` did not scan the lab locks. Adding them found 24 OSV records, which are 12 distinct issues: 8 for pydantic-ai-slim 2.0.0 and 4 for chromadb 1.5.9. | Gate fixed under [ADR 0030](../adr/0030-gate-every-lockfile-and-accept-test-only-advisories.md): every tracked lock blocks. pydantic-ai-slim cleared by its own 2.66.0 lock. The 4 chromadb CVEs are accepted test-only, review by 2027-02-07. Pydantic AI 2.66.0 is reconciled against a stub only and is not re-admitted until one real-model cycle passes |
| LAB-4 | Low | The contract's "first of" source order for `outputs` does not say that an empty value counts as absent, which the normalizer implements (`present` in `messages.rs`). | Fixed in `191116a` |
| LAB-5 | Unknown | The aborted block of 2026-10-29 ended on a 500 from `GET /api/v1/runs/{id}`. Its server log was overwritten, so the cause is unknown; it may coincide with the stack stopping. No 5xx occurred across this block's 1,780 runs. | Closed unreproduced: nothing to act on without the log, and each block now keeps its server log |
