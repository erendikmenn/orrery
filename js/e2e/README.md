# orrery-e2e-js

End-to-end tests driving the real `langsmith` JS SDK (pinned to 0.11.2, the
version of `docs/contracts/langsmith-compat.md`) against a running orrery.
`just e2e` (`scripts/e2e.sh`) starts orrery and runs them after the Python
suite; on their own:

```sh
pnpm --dir js/e2e install --frozen-lockfile
ORRERY_E2E_ENDPOINT=http://127.0.0.1:8484 pnpm --dir js/e2e test
```

They use Node's built-in test runner and the SDK. Every
`LANGSMITH_*` and `LANGCHAIN_*` variable is removed before the SDK loads
(`tests/clean-env.mjs`), so a LangSmith key in your shell is never sent.
Without `ORRERY_E2E_ENDPOINT` the tests are skipped.

The LLM experiment uses the shared Python provider policy through
`lib/providers.mjs`; it requires `uv` and the locked Python e2e environment.
Selection is OpenAI, Anthropic, then OpenRouter, advancing only for explicit
quota/credit exhaustion. Set `ORRERY_TEST_LLM_PROVIDER` to pin the provider and
`ORRERY_TEST_MODEL` to override its model. Missing/exhausted providers skip the
experiment; other failures remain failures. Public provider/model names are
reported; API keys stay in the environment of the provider subprocess.

`tests/ui_browser*.test.mjs` drive the UI in headless Chromium through
`playwright-core` instead. `just ui-e2e` (`scripts/ui-e2e.sh`) starts what they need:
its own compose project, the release binary in local mode and with API keys, and the
browser. Without `ORRERY_UI_E2E_ENDPOINT` they are skipped, so `just e2e` skips them.
