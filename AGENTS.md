# AGENTS.md

Instructions for every human and AI agent working in this repository. These
rules are not optional. If a rule blocks you, stop and say so instead of
working around it.

## What orrery is

orrery is a private (possibly open-sourced later) agent tracing and evaluation
platform. V1 goal: LangSmith core parity.

- **Ingest:** LangSmith-SDK-compatible HTTP API (`/info`, `/runs`,
  `/runs/batch`, `/runs/multipart`, projects, feedback, datasets, examples,
  experiments) and OTLP traces over HTTP (protobuf + JSON) and gRPC, with
  GenAI semconv / OpenInference / LangSmith-style attribute normalization.
- **Tracing UI + API:** workspaces, projects, runs table with filters,
  full-text search, trace tree and waterfall, run detail, threads, stats.
- **Feedback, datasets, experiments, evaluators** (LLM-as-judge via an
  OpenAI-compatible BYOK provider, code evaluators, online rules),
  **annotation queues**, and **tenancy** (org > workspace > project, API keys
  scoped to a workspace, BYOK credentials encrypted at rest).

Later goals that the data model and architecture must **not block**:
long-running spans with heartbeats and zombie detection, cross-process
multi-agent traces (W3C traceparent/baggage, `langsmith-trace`, span links),
decision-model evaluators, failure clustering, replay, a custom Rust + S3
trace engine behind a storage trait, AWS / multi-tenant SaaS deployment.

### Architecture decisions (already made)

- One Rust binary `orrery` with `--role all|api|ingest|worker`; `all` is local
  mode.
- Trace storage in ClickHouse using an **event model**: a run is a sequence of
  start/update/end (later heartbeat) events. Current run state is field-level
  last-writer-wins by `(event_time, server-assigned seq)`; nulls never
  overwrite values. Open spans must be visible. Large inputs/outputs
  (> ~64 KiB) go to the blob store with a pointer and a truncated preview.
  Every raw ingested event is also archived append-only in the blob store.
- Metadata and the job queue live in Postgres (`FOR UPDATE SKIP LOCKED`,
  per-tenant / per-provider fairness).
- Eval workers are Python 3.12 with a thin OpenAI-compatible adapter.
  **Do not add LiteLLM.**
- UI: React 19 + TypeScript + Vite SPA, TanStack Router/Query/Table/Virtual,
  Tailwind CSS v4, API types generated from OpenAPI; built assets are served
  by the Rust binary.

## Repository layout

```
crates/
  orrery-core/      domain types shared by every crate
  orrery-storage/   trace storage (ClickHouse), behind a storage trait
  orrery-meta/      metadata store (Postgres, sqlx migrations)
  orrery-blob/      blob store (object_store: local FS now, S3 later)
  orrery-ingest/    LangSmith-compatible and OTLP ingestion
  orrery-llm/       outbound LLM calls of the LLM proxy (egress policy, client)
  orrery-api/       HTTP API (axum)
  orrery-queue/     Postgres-backed job queue
  orrery-server/    the `orrery` binary (role selection, wiring)
harness/            load generator and fault proxy (independent workspace)
fuzz/               AFL++ fuzz targets and corpora (independent workspace)
python/
  worker/           `orrery-worker` package (eval worker, src layout)
  e2e/              end-to-end tests driving real SDKs against orrery
  lab/              framework lab: real agent apps, gateway, block observers
  reality/          real CLI traffic through orrery: mock vs real, campaign, corpus
  replay/           `orrery-replay`: runs an agent again from an edited step
  tools/            repository tooling (OpenAPI lint, license check)
api/                openapi.yaml: the orrery API contract (/api/v1)
js/                 Node end-to-end tests (e2e/) and the Vercel lab app (lab/)
ui/                 React SPA (pnpm)
deploy/             docker compose for local ClickHouse + Postgres
scripts/            helper scripts (check.sh mirrors `just check`)
docs/               architecture.md, adr/ (decision records), contracts/, research/
.github/workflows/  CI definition
```

`reports/` and `research_notes/` may exist locally with background research
(in Turkish). They are gitignored and must never be committed. The one report
the architecture is based on is committed, verbatim, as
`docs/research/infrastructure-research.tr.md`.

Read [docs/architecture.md](docs/architecture.md) before making structural
changes; it describes the target design and its open questions. A change that
alters an architectural decision must update that document and add or
supersede an ADR in [docs/adr/](docs/adr/README.md) in the same pull request.

## Toolchain

- Rust stable **1.94** (edition 2024, MSRV 1.94). The machine uses Homebrew
  Rust without rustup, so there is no `rust-toolchain.toml`; the MSRV is
  declared as `rust-version` in the workspace `Cargo.toml`.
- Python **3.12** with **uv**.
- Node 26 with **pnpm** for the UI.
- Docker (OrbStack locally) for ClickHouse and Postgres.
- **just** as the task runner.

## Engineering rules

### Atomic commits

- One logical change per commit. Never batch unrelated changes.
- Every commit must build and its tests must pass **at that commit**.
- A document that says something is implemented or "(tested)", or links to
  code, is committed together with or after that code and its tests, never
  before: every link and claim must hold at every commit.
- Tooling (lint scripts, `scripts/check.sh` steps, new dev dependencies) gets
  its own `build:` or `ci:` commit; runtime code is `feat` or `fix`, even in
  a scaffold.
- Never leave work uncommitted at the end of a task.
- Do not rewrite history: no `--amend` of existing commits, no rebase, no
  force push, no `reset --hard`, no branch switching unless the human asks.

### Commit message format

[Conventional Commits](https://www.conventionalcommits.org/):

```
type(scope): imperative summary

Optional body explaining why the change is needed.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>
```

- `type` is one of `feat`, `fix`, `refactor`, `test`, `docs`, `build`,
  `chore`, `ci`, `perf`.
- The message **always** ends with a blank line followed by exactly one
  `Co-Authored-By` trailer naming the agent that wrote the change, exactly
  one of:
  - `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>` (shown above)
  - `Co-Authored-By: Codex <noreply@openai.com>` (OpenAI Codex)
  - `Co-Authored-By: DeepSeek <noreply@deepseek.com>` (DeepSeek models,
    whatever harness runs them)
  - `Co-Authored-By: Gemini <noreply@google.com>` (Google Gemini)

  Claude coordinates and reviews; the other agents implement, in parallel
  git worktrees on their own branches that Claude reviews and merges.
- Use `git commit -F <file>` or a heredoc so the trailer is exact.

### Staging

- Stage explicit paths only: `git add path/one path/two`.
- **Never** use `git add -A`, `git add .` or `git commit -a`.
- Never commit `research_notes/`, `reports/`, `.env*` (except
  `.env.example`), keys, build outputs, `node_modules/`, `target/`, `.venv/`.

### Secrets

- Never print, log, or write the value of `OPENROUTER_API_KEY` or any other
  secret anywhere: files, commits, test snapshots, logs, error messages.
- Read secrets from the environment only.
- Committed credentials are limited to obviously fake local-dev values (see
  `deploy/.env.example`).

### Dependency licenses

Only permissive licenses are allowed: MIT, Apache-2.0, BSD, ISC, MPL-2.0,
Unicode, Zlib, CC0. **No** AGPL, GPL, SSPL, BSL or ELv2 dependencies. Check
the license before adding any dependency. `just lint` enforces this for Rust,
Python and UI packages (`python/tools/check_licenses.py`); the general package
exceptions are `isbot` (Unlicense) and `typing_extensions` (PSF-2.0), see
[ADR 0011](docs/adr/0011-license-exceptions-and-automated-license-checks.md).
[ADR 0020](docs/adr/0020-test-only-license-and-fixture-exceptions.md) additionally
authorizes numpy (0BSD), Pillow (MIT-CMU), PSF-2.0 and CNRI-Python
in test-only dependency groups,
CDLA-Permissive-2.0 downloaded test data, and CC-BY-4.0 / ODC-BY committed
fixtures with a NOTICE. These exceptions never extend to shipped code.
[ADR 0032](docs/adr/0032-inter-and-jetbrains-mono-under-the-ofl.md) allows exactly
two fonts under the SIL Open Font License (OFL-1.1), in the UI only: Inter
(`@fontsource/inter`) and JetBrains Mono (`@fontsource/jetbrains-mono`). They must
ship as self-hosted font files, each copy with their license text and a NOTICE; no
other package under the OFL passes.
Unreadable license metadata needs a reviewed exact-version entry in
`python/tools/manual_licenses.json`; a version change requires re-verification.

### Language

Code, comments, commit messages and repository docs are written in English.

## Tests

- **Rust:** unit tests next to the code; integration tests run against
  **real** ClickHouse and Postgres containers (`deploy/docker-compose.yml`),
  never mocks of those databases.
- **Python:** pytest.
- **UI:** vitest; `just ui-e2e` drives the built UI in headless Chromium
  (playwright-core) against a real orrery.
- **End-to-end:** drive real SDKs against a running orrery. Real LLM calls
  must use the shared Python/JS test provider chain: OpenAI (`OPENAI_API_KEY`,
  `https://api.openai.com/v1`, `gpt-4o-mini`), Anthropic (`ANTHROPIC_API_KEY`,
  `https://api.anthropic.com/v1/`, `claude-haiku-5-5`), then OpenRouter
  (`OPENROUTER_API_KEY`, `https://openrouter.ai/api/v1`,
  `anthropic/claude-haiku-5.5`). Advance only on explicit exhausted quota,
  credit or billing errors. Retry transient 429/5xx without switching.
  `ORRERY_TEST_LLM_PROVIDER` pins the provider; `ORRERY_TEST_MODEL` overrides
  its model. Record the provider used; skip cleanly when none is usable.
  Keep prompts and output limits tiny, and enforce per-run usage caps.
  Read keys from the environment at transport boundaries, never as test
  arguments or locals that traceback diagnostics could print.
- Prefer real verification over assumption: run the builds, tests and
  containers you claim work. Stop containers you started for verification
  when you are done.

## Running checks

`just` is the entry point (`just` with no arguments lists the recipes):

| Recipe | What it does |
| --- | --- |
| `just check` | Everything CI runs without containers: install from lockfiles, lint, unit tests, build. Same as `scripts/check.sh`. **Must pass before every commit.** |
| `just fmt` | Format Rust, Python and UI code in place. |
| `just lint` | rustfmt check, clippy (`-D warnings`), ruff, mypy, oxlint + prettier, tsc, OpenAPI lint of `api/openapi.yaml`, dependency license check. |
| `just test` | Unit tests: `cargo test`, pytest (without `e2e`), vitest. |
| `just test-integration` | Starts the databases and the S3-compatible store, then runs Rust tests marked `#[ignore]` (`scripts/test-integration.sh`: `cargo test -- --ignored` with the S3 test's settings). |
| `just e2e` | Starts the databases and `orrery --role all`, then runs `pytest -m e2e`. |
| `just ui-e2e` | Starts its own stack (`orrery-uiw`) and the release binary with the UI embedded, then drives the UI in headless Chromium (every `js/e2e/tests/ui_browser*.test.mjs`); takes everything down after. |
| `just lab` | Starts an isolated stack and runs a timed block of the real framework apps with observers (`python/lab/README.md`, `scripts/lab.sh`); needs `deploy/.env` set for the `orrery-w6` project. |
| `just reality` | Runs the real Claude and Codex CLIs through an isolated stack (compose project `orrery-w8`, ports 25000-25999), budget-guarded in `target/real-llm/budget.jsonl`; arguments go to `orrery-reality`, the default is one pilot run per model (`python/reality/README.md`, `scripts/reality.sh`). **Spends subscription runs.** |
| `just merge-gate` | The gate for a merge result, on a clean tree: fmt, clippy, unit tests, Python lint and types, runner discovery against the test registry, and the integration tests of the crates changed since a base, by default the first parent (`scripts/merge-gate.sh`). |
| `just fuzz <target> [seconds]` | Fuzzes one target with AFL++ (`fuzz/README.md`; `just fuzz --list` names them). Not part of `just check`. |
| `just dev-up` / `just dev-down` / `just dev-reset` | Start / stop / stop and wipe the local ClickHouse + Postgres. |
| `just run` | Run `orrery --role all` locally (extra args go to orrery). |
| `just ui-dev` | Start the Vite dev server. |

Test conventions:

- Rust tests that need ClickHouse or Postgres are marked
  `#[ignore = "needs containers: just test-integration"]` and read connection
  settings from `ORRERY_CLICKHOUSE_URL` (with `ORRERY_CLICKHOUSE_USER` /
  `ORRERY_CLICKHOUSE_PASSWORD`) / `ORRERY_DATABASE_URL`, defaulting to the
  values in `deploy/.env.example`. Tests that apply migrations create a fresh
  database named `orrery_it_<uuid>` and drop it when they finish.
- Python end-to-end tests are marked `@pytest.mark.e2e` and use the
  `orrery_endpoint` fixture; they are deselected by plain `pytest`.
- Tests that call an LLM must use the shared provider fixture (ADR 0008).
- Host ports belong to lanes in `deploy/ports.toml`, all below Linux's ephemeral
  range; [docs/testing/port-lanes.md](docs/testing/port-lanes.md) says why and how
  a worktree moves. A process a test starts takes a free port, not a fixed one.

The underlying commands, if you need to run one directly:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
uv run --directory python ruff check
uv run --directory python ruff format --check
uv run --directory python mypy
uv run --directory python pytest
pnpm --dir ui install --frozen-lockfile
pnpm --dir ui lint
pnpm --dir ui typecheck
pnpm --dir ui test --run
pnpm --dir ui build
uv run --directory python --locked python tools/lint_openapi.py ../api/openapi.yaml
uv run --directory python --locked python tools/check_licenses.py ..
docker compose -f deploy/docker-compose.yml up -d --wait
scripts/test-integration.sh
docker compose -f deploy/docker-compose.yml down
scripts/e2e.sh
```
