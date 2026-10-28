# orrery-e2e-js

End-to-end tests driving the real `langsmith` JS SDK (pinned to 0.11.2, the
version of `docs/contracts/langsmith-compat.md`) against a running orrery.
`just e2e` (`scripts/e2e.sh`) starts orrery and runs them after the Python
suite; on their own:

```sh
pnpm --dir js/e2e install --frozen-lockfile
ORRERY_E2E_ENDPOINT=http://127.0.0.1:8484 pnpm --dir js/e2e test
```

They use Node's built-in test runner and nothing but the SDK. Every
`LANGSMITH_*` and `LANGCHAIN_*` variable is removed before the SDK loads
(`tests/clean-env.mjs`), so a LangSmith key in your shell is never sent.
Without `ORRERY_E2E_ENDPOINT` the tests are skipped.
