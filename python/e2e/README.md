# orrery-e2e

End-to-end tests for orrery. They drive the real `langsmith` and OpenTelemetry
SDKs against a running orrery and make real LLM calls through OpenRouter.

- `OPENROUTER_API_KEY` must be set for tests that call an LLM; without it
  those tests are skipped. The key is read from the environment only and is
  never printed or written anywhere.
- `ORRERY_TEST_MODEL` overrides the default model
  (`anthropic/claude-haiku-5.5`). Keep token usage tiny.
- The suite talks only to the orrery under test: it removes every
  `LANGSMITH_*` and `LANGCHAIN_*` variable from its own environment and
  from the processes it starts, so a LangSmith key in your shell is never
  sent anywhere.
- Runs are read back through orrery's LangSmith-compatible API with the
  SDK's own `read_run`.
- `scripts/e2e.sh` starts `orrery --role all` with the eval worker under
  its supervision and a second orrery that requires API keys, both with a
  master key generated for the run. `tests/test_worker_jobs.py` stores the
  OpenRouter key as a provider credential of the second one's workspace
  (only through the API; it is checked to appear in no answer and no log)
  and runs a connection test as a job of the worker.
