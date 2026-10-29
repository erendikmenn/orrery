# orrery-e2e

End-to-end tests for orrery. They drive the real `langsmith` and OpenTelemetry
SDKs against a running orrery and make real LLM calls through the selected provider.

- LLM tests use `llm_provider`: OpenAI, Anthropic, then OpenRouter. Missing
  keys are skipped; explicit quota/credit exhaustion advances the chain.
  Transient 429/5xx retry without switching. Other failures fail the test.
- `ORRERY_TEST_LLM_PROVIDER` pins a provider; `ORRERY_TEST_MODEL` overrides
  its model. Provider names are recorded in pytest properties and stderr.
- Keys remain in environment variables; fixture values contain only public
  configuration. The JS suite uses the same Python policy through a JSON-lines
  subprocess bridge. Keep token usage tiny.
- The suite talks only to the orrery under test: it removes every
  `LANGSMITH_*` and `LANGCHAIN_*` variable from its own environment and
  from the processes it starts, so a LangSmith key in your shell is never
  sent anywhere.
- Runs are read back through orrery's LangSmith-compatible API with the
  SDK's own `read_run`.
- `scripts/e2e.sh` starts `orrery --role all` with the eval worker under
  its supervision and a second orrery that requires API keys, both with a
  master key generated for the run. `tests/test_worker_jobs.py` stores the
  selected provider key as a provider credential of the second one's workspace
  (only through the API; it is checked to appear in no answer and no log)
  and runs a connection test as a job of the worker.
