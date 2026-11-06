# orrery-reality

Real Claude and Codex CLI runs as test traffic for orrery. A run works on a
synthetic project in a throwaway sandbox, and its traces reach orrery through
three independent channels. The result is compared twice: with ground truth from
the CLI and the sandbox, and with the clean-room oracle's layer predictions from
the exact bytes on the wire. Findings and pilot numbers are in
[docs/testing/real-llm.md](../../docs/testing/real-llm.md).

## Run

```sh
just reality                                # pilot: one run per model, scenario fix-calc
just reality pilot --scenario big-output    # the same with offloaded output and tool errors
just reality run --model gpt-6-luna         # one model
just reality resend <run_id>                # stored run through both SDKs, no model call
just reality resend <run_id> --drop-cost    # the same, letting orrery price the tokens
uv run --directory python --locked orrery-reality budget
```

`scripts/reality.sh` builds the server, starts compose project `orrery-w8` on ports
49000-49999, and removes its containers and volumes on exit. The campaign guard is
not used: it accepts only `orrery-campaign-*` names on ports 30000-39999. The stack
module enforces the project name and port range itself. Needs Docker, the `claude`
CLI signed in to a subscription, and the Codex CLI inside ChatGPT.app.

## Guards

Enforced in code before every call, with an append-only ledger in
`target/real-llm/budget.jsonl`. A reservation is never refunded, and a stop row is
permanent until a human decides otherwise. When a guard stops a run, what exists
is kept.

| Model | Path | Limit | Stop |
| --- | --- | --- | --- |
| `claude-haiku-5-5` | `claude` CLI, subscription | 300 runs for the workflow | any rate-limit or usage-limit message |
| `gpt-6-luna`, `gpt-6.1-terra` | `/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex`, ChatGPT plan | none | `credits.balance` below its first reading: paid credits are being spent |

`used_percent` is written to the ledger for information only. Any other model is
refused. Do not substitute `gpt-5.6-terra`; if `gpt-6.1-terra` stops working, stop
and report it. A run fails unless the stream shows `apiKeySource: none` and the
requested model (Claude) or the session rollout shows the requested model (Codex).
Provider variables never reach a child: its environment is built from an allowlist.

The Homebrew `codex` on PATH is older and refuses `gpt-6.1-terra` with a ChatGPT
account. `--model haiku` resolves to a wrong id. OpenRouter and API-key paths are
not used here.

## Sandbox

Each run gets a fresh `target/real-llm/sandbox/run-*` that is its own git root.
Claude gets an explicit tool list and allow rules scoped to `./**`, never a
permission bypass, and a real run confirmed that a write to `../` is refused.
`CLAUDE_CODE_DISABLE_CLAUDE_MDS` and `CLAUDE_CODE_DISABLE_AUTO_MEMORY` are required:
without them CLAUDE.md discovery walks up into this repository, and a real run read
`AGENTS.md` from there, because those files skip the read permission check. Codex
uses `--sandbox workspace-write` or `read-only`. Ground truth lists any tool call
that named the repository outside the sandbox.

## Channels

| Channel | Producer | Wire |
| --- | --- | --- |
| `langsmith` | the real `langsmith` client, from what the CLI reported | zstd multipart |
| `otel` | the real OpenTelemetry SDK with GenAI attributes | OTLP/HTTP protobuf |
| `native` | the CLI's own exporter: a third party's bytes | OTLP/HTTP protobuf |

Both CLIs export spans natively, confirmed by real runs:

- **Claude** with `CLAUDE_CODE_ENABLE_TELEMETRY=1`,
  `CLAUDE_CODE_ENHANCED_TELEMETRY_BETA=1`, `OTEL_TRACES_EXPORTER=otlp` and the
  `OTEL_EXPORTER_OTLP_TRACES_*` settings. One trace per run.
- **Codex** with `-c otel.trace_exporter={otlp-http={endpoint=...,protocol="binary",headers={...}}}`,
  a per-run override that leaves `config.toml` alone. Runs so far sent 1,393 to
  2,332 spans in 56 to 59 traces, mostly internals.

Native spans from Claude carry `user.email`, `user.id` and `organization.id`, and
those land in the ledger and the stack. Both stay local: `target/` is gitignored and
the stack's volumes are removed on exit.

A CLI reports cost for a session, never for a call. The last model call carries the
whole figure and the others report zero, because a call with no cost would be priced
by orrery and the trace total would stop being the CLI's.

## What a run leaves in `target/real-llm/runs/<run_id>/`

| File | Content |
| --- | --- |
| `stream.jsonl`, `stderr.txt` | the CLI's raw output |
| `record.json` | the parsed run, for `resend` |
| `ground-truth.json` | CLI totals and sandbox changes, independent of orrery |
| `ledger-{langsmith,otel,native}.jsonl` | exact bytes and answers in [ledger v1](../oracle/LEDGER.md) |
| `comparison-{langsmith,otel}.json` | one row per fact, ground truth against orrery |
| `oracle-{channel}.json`, `.html` | L0-L15 report |
| `summary.json` | all of the above in brief |

The oracle is not modified. `predict.py` narrows a real operation to the declared
subset of its live normalizer and counts everything removed. A difference in a field
it has no model for is a `spec_gap` with a reason, and any other difference stays a
failure. Ground truth covers what those gaps leave open.

## Reading CLI streams

Samples in [samples/](samples/) come from real runs through `scrub.py`.

- Claude: the usage on `assistant` events is a start-of-stream placeholder. Per-call
  counts need `--include-partial-messages` and its `message_delta`; only those sum to
  the `result` totals. `input_tokens` excludes cached tokens.
- Codex: `--json` carries neither the model nor per-response usage, so both come from
  the session rollout, of which only named fields are read. `input_tokens` includes
  cached tokens.

Parser sums are checked against the stream totals on every run. Commit no raw
transcript or ledger: run `just secrets` on anything added to `samples/`.

## Checks

Unit tests run offline in `just check`, including both real SDKs against a stub.
`tests/test_regressions.py` holds strict xfails for product findings and needs a
running orrery (`just e2e`).
