# orrery-e2e

End-to-end tests for orrery. They drive the real `langsmith` and OpenTelemetry
SDKs against a running orrery and make real LLM calls through OpenRouter.

- `OPENROUTER_API_KEY` must be set for tests that call an LLM; without it
  those tests are skipped. The key is read from the environment only and is
  never printed or written anywhere.
- `ORRERY_TEST_MODEL` overrides the default model
  (`anthropic/claude-haiku-5.5`). Keep token usage tiny.
