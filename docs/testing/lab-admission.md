# Campaign B-5 admission report (2026-10-29)

Status: provider fixture migrated; framework applications and the timed lab
are **not implemented or verified**. No 30-minute block was run.

## Provider verification

[ADR 0008](../adr/0008-testing-with-real-containers-and-openrouter.md) defines
OpenAI → Anthropic → OpenRouter selection. The shared implementation is
[`providers.py`](../../python/e2e/src/orrery_e2e/providers.py); Node delegates to
it through [`providers.mjs`](../../js/e2e/lib/providers.mjs). Eleven unit cases
exercise missing keys, explicit quota exhaustion, provider/model pins and
bounded retries that never change providers for transient errors. Transport
errors are sanitized, and provider configurations contain environment variable
names rather than key values.

Python selects with a two-token probe at each LLM test's setup and records the
provider/model in pytest properties and its terminal summary. SDK clients and
BYOK credentials then stay bound to that selection for the test's lifetime.
The Node bridge applies the chain to each completion. **Python SDK/BYOK calls
that exhaust credits after setup do not automatically change providers or
replay a test with side effects.** A future long-running lab must handle this
boundary explicitly; fixture setup alone is not a continuous provider router.
Anthropic/OpenRouter live behavior and mid-request exhaustion were not tested.

The specified OpenAI default `gpt-4.1-nano` returned HTTP 404 with
`model_not_found` using the available key, including its dated alias. This is
not quota exhaustion and correctly fails without fallback. The default remains
unchanged. OpenAI accepted the explicit override `gpt-4o-mini`:

```sh
ORRERY_TEST_MODEL=gpt-4o-mini scripts/e2e.sh -x
```

Result: **48 Python e2e passed**, one intentionally skipped opt-in
`ORRERY_RUNNER_BENCHMARK` test; **12 Node e2e passed**. The stack used
`COMPOSE_PROJECT_NAME=orrery-w6`, ClickHouse ports 46123/46900, Postgres 46432,
S3 46333, HTTP 46484/46485 and gRPC 46317/46318. Existing native experiments,
online evaluations and annotation tests ran; this is not evidence of a lab
runner or a timed lab block.

The migration also removed provider-specific price assumptions and compared
OTLP's normalized model with the actual response model (OpenAI returns the
dated `gpt-4o-mini-2024-07-18` alias). The reviewed registry retains 1,220
root-suite cases, including 438 pytest cases. Pricing clause links no longer
supported by the changed assertions were removed from that test.

## Framework dependency admission

Candidate environments were resolved and installed only for license inspection,
using separate test dependency groups. No candidate manifest, lockfile or
framework dependency was admitted to the repository. The existing worker and
e2e environments retain their original dependency locks.

The general candidate used these exact pins: LangChain 1.4.7,
langchain-openai 1.7.3, LangGraph 1.2.18, OpenAI Agents 0.20.0,
llama-index-core 0.14.25, llama-index-llms-openai-like 0.8.1,
pydantic-ai-slim 2.0.0 (OpenAI extra), smolagents 1.26.0 (OpenAI extra),
LangSmith 0.14.13 and OTel SDK/HTTP exporter 1.45.1. Its OpenInference
instrumentations were openai-agents 2.6.0, llama-index 4.6.1 and smolagents
0.1.43. The resolved graph contained 136 packages.

OpenAI Agents 0.24.0 and Pydantic AI 2.63.0 require OpenAI SDK 3.x, while
LlamaIndex's selected OpenAI integration requires SDK <3. Compatible older
Agents/Pydantic releases resolved the general candidate. CrewAI 1.15.33 also
requires SDK <3 and was inspected in a separate 151-package candidate with
OpenInference CrewAI 1.1.21, LangSmith 0.14.13 and OTel HTTP exporter 1.45.1.
LiteLLM is an optional CrewAI extra and was not selected.

The existing `python/tools/check_licenses.py` policy functions rejected the
following installed general-candidate distributions:

| Distribution | Reported license | Dependency path |
| --- | --- | --- |
| greenlet 3.5.6 | MIT AND PSF-2.0 | LlamaIndex → SQLAlchemy asyncio → greenlet |
| defusedxml 0.7.1 | PSF-2.0 | LlamaIndex → NLTK → defusedxml |
| aiohappyeyeballs 2.7.1 | PSF-2.0 | LlamaIndex → aiohttp → aiohappyeyeballs |
| regex 2026.9.29 | Apache-2.0 AND CNRI-Python | NLTK/tiktoken → regex |
| smolagents 1.26.0 | No SPDX information recognized | Direct requirement |
| tiktoken 0.14.0 | No SPDX information recognized | LangChain/Pydantic AI/LlamaIndex |

The first four are policy rejections, not permission to bypass the license
checker. The last two need license-file verification and metadata handling;
missing recognized metadata alone does not establish a forbidden license.
The CrewAI candidate additionally reported an unrecognized multi-license field
for pypdfium2 5.14.0 and missing recognized metadata for crewai, crewai-core,
crewai-cli 1.15.33 and cel-python 0.5.0; it also contains rejected
`aiohappyeyeballs` and `regex` licenses.

ADR 0020 admits test-only numpy/Pillow, not these additional licenses.
AGENTS.md instructs implementers to stop when a rule blocks work rather than
work around it. Therefore B-5 admission stopped before implementing the apps.
No license exception, transitive-dependency suppression, or relaxed checker
was introduced.

## Outstanding work

- Resolve dependency admission through the coordinator under the existing
  policy; metadata-only findings still need verification against license files.
- Implement and lock the Python and JS framework apps, independent producer
  ledgers, transport checks and third-party telemetry/egress verification.
- Implement `scripts/lab.sh`, continuous consistency observers, usage-derived
  spending caps, rules, experiments and annotation traffic.
- Handle quota exhaustion during long-running Python/BYOK workloads without
  replaying side effects or misattributing the provider/model.
- Run and report a real 30-minute block only after admission and implementation.
