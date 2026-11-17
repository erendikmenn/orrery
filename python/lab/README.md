# Framework lab

This is a small local-mode B-5 lab, separate from the shipped Python worker.
Dependencies are exact pins in the `test` group of `pyproject.toml`; CrewAI
and Pydantic AI have their own locks in `envs/crewai` and `envs/pydantic-ai`,
and the JS lab has its own development-only manifest and lock. `just check`
installs and checks all four dependency graphs. The repository's
forbidden-dependency guard also scans these manifests and locks. No LiteLLM dependency or extra is used.

## Run

Create `deploy/.env` from `deploy/.env.example`, set
`COMPOSE_PROJECT_NAME=orrery-w6`, and assign **every** database, S3, HTTP and
gRPC host port to 24000–24999. The lab reserves 24600 for its provider gateway
(`ORRERY_LAB_PROVIDER_PORT` overrides it). Never share this project with another
running test stack. The script starts the databases, builds the server, runs
`--role all` with its supervised evaluator worker, and removes its containers
and volumes on exit. On macOS it prevents idle sleep for the script's lifetime.

```sh
uv sync --project python/lab --locked --group test
uv sync --project python/lab/envs/crewai --locked --group test
uv sync --project python/lab/envs/pydantic-ai --locked --group test
pnpm --dir js/lab install --frozen-lockfile
scripts/lab.sh --duration 1800 --interval 60 --budget 0.10
```

`--apps langchain,raw-otel,vercel` narrows the matrix. `--output target/lab/name`
selects a new artifact directory. `--duration 1` executes one complete smoke
cycle. `--continue-on-error` keeps a block running: it records each failed app
with its reason and each observer alarm, and still returns a failing status.
Normal runs stop at the first failed app or observer.
A cycle finishes before the next interval begins; the requested duration is a
minimum, not a deadline that kills in-flight work. Final online evaluation
settlement has an additional bounded 120-second wait.

The parent uses the shared test provider policy (ADR 0008). Only that parent
receives provider credentials. App children have the three provider keys
removed and use a dummy credential against the loopback gateway. Framework
socket connections are guarded to permit loopback only; OpenAI Agents' default
cloud trace processors are replaced. This is verification of well-behaved SDK
exporters, not an OS sandbox for hostile programs or subprocesses.

## Stub provider

`just e2e` starts the unchanged `pydantic-ai` app as the lab does and reconciles
it against the running orrery, with no provider key. Its provider is
[`stub_provider.py`](orrery_lab/stub_provider.py), a loopback server scripted as
a tool call, a `final_result` the output type refuses, then a valid one, with
real-shaped usage. This proves the trace path and the validation retry. It says
nothing about a real provider, so it never counts toward admission.

Pydantic AI 2.66.0 has passed only against this stub. It is not re-admitted
until one real-model cycle passes: `scripts/lab.sh --apps pydantic-ai --duration 1`
with a tool-capable provider key. That cycle has not run.

## Chroma in the CrewAI environment

CrewAI imports `chromadb` at load time, and that package has advisories with no
fix. No lab code uses it. At the end of a CrewAI run, `run_app.py` fails if a
Chroma client started ([`tripwire.py`](orrery_lab/tripwire.py)). This runs only in
key-free app children, never in `just check`, which imports neither package.

## Applications and independent checks

Each cycle rotates through synthetic orders 42, 43 and 44, with known statuses
`shipped`, `pending` and `delivered`. The final answer must contain the expected
status. Every application runs in a fresh process/project.

| App | Work performed | Trace path |
| --- | --- | --- |
| `langchain` | Real tool-calling agent, order lookup, streamed answer | Native LangSmith callbacks |
| `langgraph` | Researcher and writer nodes, memory checkpointer and thread ID | Native LangSmith callbacks |
| `openai-agents` | Triage-to-specialist handoff, lookup function, bounded turns | OpenInference Agents → OTLP/HTTP |
| `llamaindex` | Retrieval over three synthetic documents, deterministic local embedding, real model answer | OpenInference LlamaIndex → OTLP/HTTP |
| `pydantic-ai` | Lookup tool and typed `Answer` result | Native GenAI → OTLP/HTTP |
| `smolagents` | Bounded `ToolCallingAgent`, lookup and final answer | OpenInference smolagents → OTLP/HTTP |
| `crewai` | Sequential crew: researcher with a lookup tool, writer with its context | OpenInference CrewAI event listener → OTLP/HTTP |
| `raw-otel` | Tool, streamed chat and a caught deterministic tool exception | Explicit GenAI attributes → OTLP/HTTP |
| `vercel` | `generateText` and `streamText`, both checked against ground truth | Native experimental telemetry → OTLP/HTTP |

LangSmith producers record their create/update payloads before transmission;
the observer compares names, types, parent IDs, errors and complete inline
inputs/outputs with `/api/v1/runs/{id}`. OTel producers retain the actual SDK
spans independently of export, then compare IDs, parents, names, attributes,
normalized content and emitted token counts. A second audit compares stored leaf-token totals directly with
the gateway's independent provider usage, excluding ancestor rollups and nested
framework wrappers. Their trace skeletons must contain
exactly the producer's IDs. Negative unit cases prove that corrupted content,
parent links, token counts, missing errors and extra tree entries raise alarms.

Vercel's native `ai.*` attributes are checked for preservation, and its model
calls for their normalized type, tokens and content (OTLP mapping rules 5).
Fractional timing attributes allow four machine epsilons of JSON round-trip error. Integer counts, strings,
arrays and attribute names remain exact.

The gateway sends genuine streamed provider requests and forwards their SSE
bytes. It buffers the response to reconcile final usage before releasing it to
the SDK. Streaming assembly is exercised; network first-token latency is not
measured by this profile.

## Controls, observers and accounting

Pydantic AI reads provider usage through `genai-prices`, so a change on either
side can lose fields. The isolated compatibility gate in `checks/usage.py` runs
on the `envs/pydantic-ai` lock and verifies a full OpenAI usage object through
the real SDK parser, including zero-valued detail fields.

The runner creates one real code evaluator and online project rule, an
annotation queue, and a two-example LangSmith SDK experiment with exact-answer
feedback. Every successfully reconciled app creates a control run. The queue
observer adds, reserves and completes that run, while the online evaluator
returns `lab_integrity = 1`. Each cycle checks readiness, zero failed jobs and
exact queue completion counts. Final settlement requires one successful online
job and exactly one positive feedback item per control run. These checks are
separate from the app producer/API reconciliation.

The metric observer reads the exporter's `orrery_` namespace and byte-unit
reservation gauges. It requires the traffic and reservation families produced
by the controls, so an empty, truncated or incompatible response stops the block
instead of reporting zero. Labelled rejection families may be absent until their
first event; counter resets are alarms too. Keys follow the pinned Rust
exporter's syntax and monitored label sets. Malformed keys, invalid values and
duplicate series (including reordered labels) fail before aggregation. The
real-server contract is checked by `python/e2e/tests/test_lab_metrics.py`,
without a model call.

Three more observers look at the block as a whole. After every cycle the drift
observer reads `/metrics` and the server's RSS; a rise in 5xx responses, failed
ingest requests, rejected operations, memory budget rejections or writer
retries is an alarm that names the labelled route, and memory still reserved at
idle at the end is another. At the end a sweep re-reads every reconciled run and
repeats its usage audit, so a run that changed or vanished after its first check
is caught. A secret scan then searches the block's artifacts and server log for
each provider key: plain, base64, base64url, URL-encoded, hex, JSON-escaped,
split across lines, or a 12-character prefix. It reports file and encoding,
never the match.

The gateway reserves a conservative charge before each external request, with
at most 256 output tokens and a 64-KiB request body. It limits an app invocation
to ten successful calls and USD 0.01; the default block limit is USD 0.10, with
an absolute configurable ceiling of USD 12. Provider-reported prompt and output
tokens settle the reservation. Missing usage retains the reservation and fails
the call. Unknown model prices fail before external I/O. Transient 429/5xx retry
the same provider; explicit quota/credit exhaustion alone advances the chain.

The built-in `gpt-4o-mini` rates are USD 0.15/M input and USD 0.60/M output,
from [OpenAI's model pricing](https://developers.openai.com/api/docs/models/gpt-4o-mini)
(verified 2026-10-29). The two fallback models use the USD 0.10/M and 0.50/M of
the seed prices in migration 0007, so a chain switch does not stop a block for
want of a price. Cached-input discounts are intentionally ignored, so reported
cost is a conservative usage-derived estimate, not an invoice. A provider's
explicit `usage.cost` takes precedence. Other models require positive
`ORRERY_LAB_INPUT_USD_PER_M` and `ORRERY_LAB_OUTPUT_USD_PER_M`. No successful
call is treated as free because pricing or usage is absent.

Anthropic's compatible endpoint refuses `temperature` for the chain's model, so
the gateway drops it for that provider. Output limits are 128 tokens: its hidden
reasoning can use up 40 tokens and leave an empty answer. A refused or capped
request answers the app with 502 and writes its reason to `gateway-errors.jsonl`;
authentication refusals keep only their type, since their text can quote a key.

Artifacts stay under ignored `target/lab/`: per-app result/log files,
`usage.jsonl` containing actual provider/model, tokens and charge,
`gateway-errors.jsonl` when a request failed, a copy of the server log, and `report.json` containing per-app outcomes, failures with
their reasons, alarms, drift samples, elapsed time and spending per
provider/model. The failure path retains the usage-derived accounting and any
conservative unsettled reservations.

## Boundaries

CrewAI 1.15.33 runs on its native OpenAI route, so no LiteLLM is present. Its
environment leaves out `pdfplumber`, which only its unused PDF knowledge source
imports; that keeps pypdfium2, an unused native PDF engine, out of the lock
([ADR 0020](../../docs/adr/0020-test-only-license-and-fixture-exceptions.md#amendment-guarding-the-crewai-exclusion-2026-11-07)
records the reason and the guards). CrewAI's own telemetry, tracing and version
check are off, and the egress guard would fail the app if any of them connected.

This small profile covers the requested framework families. It does not claim
the entire scenario catalog's X17 gate: split roles, multiple tenants, all 17
applications, cross-process graph resume, dual-protocol parity, chaos, replay
auditors, resource drift thresholds, every O1–O6 observer, all I1–I25
invariants, official tutorial coverage or eight-hour soak runs remain separate
campaign work. Synthetic fixture retrieval is not a quality benchmark.
