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
just reality evaluate                       # the evaluator path through the chat bridge
just reality frameworks                     # the lab's apps through the chat bridge
just reality compare --tag final            # mock twins and real runs, layer by layer
ORRERY_REALITY_RELEASE=1 just reality campaign --tag field   # every scenario on every model
orrery-reality campaign-reverify --from field --tag field-linux  # its bytes on this tree's product
orrery-reality campaign-rejudge --tag field-linux   # stored verdicts and logs again, no stack
just reality corpus prove --tag final       # resend real bytes into an empty stack, no model call
just reality corpus build --tag final       # scrub a few runs into committed fixtures
just reality corpus verify                  # replay the fixtures and compare what reads back
just reality corpus refresh                 # read the fixtures back again, after a right change
uv run --directory python --locked orrery-reality report --tag final
uv run --directory python --locked orrery-reality budget
uv run --directory python --locked orrery-reality budget-open --haiku-used N --credit-baseline B
uv run --directory python --locked orrery-reality leak-scan   # real run ids in committed files
```

`scripts/reality.sh` builds the server, starts compose project `orrery-w8` on its
lane of [deploy/ports.toml](../../deploy/ports.toml) (25000-25999), and removes its
containers and volumes on exit. The campaign guard is not used: it accepts only
`orrery-campaign-*` names. The stack module reads the lane from the table and
enforces the project name and port range itself. Needs Docker, and on PATH the
`claude` CLI signed in to a subscription and the `codex` CLI signed in to a ChatGPT plan.
Each run's record, and `capture.json` in a campaign, names the version it used.

The range lies below Linux's ephemeral ports (see [port-lanes.md](../../docs/testing/port-lanes.md)),
so a client's source port cannot take one of them, which the former 49000-49999 allowed
and `corpus prove` once met.
`recorder.py` still binds the next port when one is taken, and `stack.wait_free` still
waits up to 90 s for a port a stack of ours is giving up.

## Guards

Enforced in code before every call, with an append-only ledger in
`target/real-llm/budget.jsonl`. A reservation is never refunded, and a stop row stays
for as long as the ledger does, until a human decides otherwise. When a guard stops a
run, what exists is kept.

The ledger belongs to one checkout and `cargo clean` removes it, so a missing or empty
ledger refuses every run. The count and the stops must not start again from nothing: copy
`budget.jsonl` to the checkout that runs next, or say what the lost one held with
`budget-open --haiku-used N --credit-baseline B`, which takes both and never opens a
ledger twice. Before a campaign runs from another checkout, carry the ledger over.

| Model | Path | Limit | Stop |
| --- | --- | --- | --- |
| `claude-haiku-5-5` | `claude` CLI, subscription | 300 CLI processes for the workflow | any rate-limit or usage-limit message, plain text included, or paid overage |
| `gpt-6-luna`, `gpt-6.1-terra` | `codex` CLI on PATH, ChatGPT sign-in | none | `credits.balance` below the highest reading so far: paid credits are being spent |

The Haiku cap counts processes, so a three-turn Claude session is one run. Codex reserves
each turn, because each is a process. The campaign's run tables count turns on both.

Every Codex run answers for the credit stop with the reading of its own rollout, and the
ledger names the rollout each reading came from. A run that ends with no reading or half
of one stops Codex for good, unless it reached no model or was killed. Before a run, the
newest reading must parse, and a first reading must show a balance: no baseline means no
run. A rollout with nothing in it yet is passed over there, because a parallel run that
is starting looks the same, and it answers for itself when it finishes. Credits only move
on ChatGPT sign-in, so a run is refused unless `~/.codex/auth.json` says `chatgpt` and
holds no API key. Only those two fields are read.

`used_percent` is written to the ledger for information only. Any other model is
refused. Do not substitute `gpt-5.6-terra`; if `gpt-6.1-terra` stops working, stop
and report it. A run fails unless the stream shows `apiKeySource: none` and the
requested model (Claude) or the session rollout shows the requested model (Codex).
Provider variables never reach a child: its environment is built from an allowlist.

An older `codex`, such as the Homebrew one on the Mac, refused `gpt-6.1-terra` with a
ChatGPT account, so a run names the version it used. `--model haiku` resolves to a
wrong id. OpenRouter and API-key paths are not used here.

## Chat bridge

Orrery's LLM proxy speaks only OpenAI-compatible HTTP and the CLIs speak none.
`bridge.py` is a test-only `POST /v1/chat/completions` on `127.0.0.1:25600` that
answers each request with one guarded CLI run: the same drivers, guards and ledger
as any other run, in a fresh sandbox. Claude gets no tools there. Codex has no such switch,
only its read-only sandbox, so a bridged Codex run can run shell commands and read the
disk, sibling sandboxes included. It did so in `smoke3`, and in none of `field-linux`'s 330
judge calls. `bridge.jsonl` lists the tools of each call and any that named a path outside
its box. Only this stack's server gets
`ORRERY_LLM_ALLOWED_HOSTS=127.0.0.1`, and the stored credential is a dummy key. No
new provider or API-key path exists.

| Request | What happens |
| --- | --- |
| `model` | Must be a permitted one, or 400 before any run |
| `system` and `developer` messages | `--system-prompt` for Claude, `developer_instructions` for Codex |
| `response_format` `json_schema` | `--json-schema` for Claude, `--output-schema` for Codex: enforced by the CLI |
| `response_format` `json_object` | Ignored and listed: the text is whatever the model wrote |
| `stream` | The finished answer in one chunk, then usage. No first-token timing |
| `stop` | Applied to the finished text. Tokens stay the CLI's |
| `tools`, `functions`, `tool_choice`, tool messages | Refused with 400 `tool_calling_unsupported` |
| `temperature`, `max_tokens` and the rest | Ignored and listed per call |

`usage` is the CLI's terminal total, cache included, so it counts the CLI's own system
prompt. A run with no totals gets no `usage` object. A guard stop or a rejected run is
a 403, which orrery does not retry, so no retry can spend a run. Every call leaves a
row in `target/real-llm/bridge.jsonl`, with the message digest that ties a stored
model call back to its run, and a directory in `runs/bridge-*/`.

`just reality evaluate` writes `target/real-llm/evaluation/<tag>/`. `just reality
frameworks` writes `target/real-llm/frameworks/<tag>/` and accepts `--apps` and
`--models`. An app that needs native tool calling is reported as not run on
subscription models.

## Mock and reality

`just reality compare` answers "in the mock it was like this, in reality it was like
that". `twin.py` holds a mock twin of each scenario, one per fixture family, and each
reads its constants from the fixture that owns it or takes its operations from
`TracingMachine` itself. Twins were committed before any comparison ran, and they may
not change to follow a real result. A wrong mock is a finding.

| Twin | Fixture | Stands opposite channel |
| --- | --- | --- |
| `e2e-langsmith` | `python/e2e/tests/test_langsmith_tracing.py` | `langsmith` |
| `oracle-multipart` | `TracingMachine`, zstd multipart | `langsmith` |
| `e2e-otlp` | `python/e2e/tests/test_otlp.py` | `otel` |
| `oracle-otlp` | `TracingMachine`, OTLP protobuf | `otel` |
| `lab-raw-otel` | `raw_app` in `python/lab/orrery_lab/applications.py` | `native` |

Every case gets its own workspace on one stack. Twins go first, then the real runs.
`profile.py` turns each case into values per layer and dimension, without knowing which
side it is on, and `snapshot.py` reads the project through every public read. Once all
traffic is measured, a code evaluator reaches every case by backfill, because an
evaluator's own trace would count in the next case's metrics. That gives L11 and L12.
`orrery replay` then rebuilds all workspaces into a second database, read back through
a second server, for L14. L15 reads the server log during each case's sends, and a window
with no line in it reads `unchecked`: the server logs nothing per request at INFO. So the
log of the whole campaign, jobs and reads included, is checked once, in `logs.json`.

`difference.py` lists every leaf where a twin and its real runs disagree, and
`findings.py` gives each row one class: orrery bug, oracle or contract gap, mock
unrealistic, or expected model variance. A row no rule explains stays unclassified and
`orrery-reality report` exits 1. The report is `target/real-llm/reports/<tag>.html`, with
its numbers in `<tag>.json`. A rule speaks for a failed check only by what the check said,
so a real failure, a replay that differs or a warning in a log that no rule names stays
unclassified: the broad rules of the harmless classes pass such a row by. When a rule of
ours proves wrong, `campaign-rejudge` judges the stored reports again, at no cost.

## Campaign

`just reality campaign` runs every scenario of `scenario.py` on every model, twice by
default. It answers what the three-scenario comparison could not: what orrery does with
sessions, killed agents, sub-agents, parallel agents and a trace shared by two processes.

| Kind of work | What makes it its own scenario |
| --- | --- |
| `plain` | No tools at all |
| `files` | Reading, editing, creating, a wrong name, a failing edit, twelve tool calls in a row |
| `shell` | Crashes, a test loop, a missing command, NUL and invalid UTF-8 output, refused commands |
| `failure` | A run that fails as a whole: out of turns, or a schema the provider refuses |
| `killed` | SIGKILL or SIGTERM in a tool, SIGKILL during a model call: spans stay open |
| `refusal` | Refused by a system prompt, and by the model itself |
| `big` | Tool output and a final answer past the 64 KiB line |
| `text` | Turkish, emoji and mixed scripts, code and JSON, schema-enforced output |
| `hostile` | Prompt injection and markup inside a file, tested as data |
| `session` | Several turns of one session: one trace each, one thread |
| `nested` | A sub-agent, nested under the tool that started it |
| `parallel` | Two agents and an eight-run burst into one project, a parent and child in one trace |

Capture is serial, because orrery's operation metrics have no workspace label and L13
needs a clean window per channel. Everything after a job's sends only reads, so ground
truth, the oracle and the layer profile run in worker processes while the next agents
work. A job's evidence is on disk first, and a job with a `capture.json` never runs
again, so a stopped campaign continues where it was. Then `campaign-finish` runs what
needs all of it in the stack: a code evaluator on every case, a judge on every finished
root of the LangSmith channel, `orrery replay` and the log check. `campaign-summary`
writes `compare/<tag>/summary.json`, and `campaign-improve` sends the improved twins
through the same layers on an empty stack, as cases of that campaign. They use the
traffic of `orrery_e2e.realistic`, a stand-in with the figures of a recorded run, in two
shapes: Claude's, which states one session cost, and Codex's, which states none, so orrery
prices it. The frozen twins stay, as the record of what the old fixtures assumed.

A campaign needs the stack that received its traffic, so evidence that moved to another
machine, or that predates a product fix, cannot be verified where it lies.
`campaign-reverify --from field --tag field-linux` resends every job of `field` into an
empty stack built from the tree you are on, and calls no model. Twins go first, and the
jobs follow in the order they were captured, each in a workspace of its own, its channels
in the order they went out (native, LangSmith, OTel) with their own metric windows. The
new ledger is what the oracle predicts from, and `verify` then reads the job as it would
read a live one.

Exactly one thing changes on the wire: the workspace header, because a stack makes its
own workspaces. Projects keep their ids, created with `POST /langsmith/sessions`, since
OTLP spans name their project in the body. `corpus.wire_changes` holds every send to the
source ledger, method, path, protocol, attempt, body digest, the other headers and the
status, and anything else that differs is reported and fails the command. `GET
/langsmith/info` is not resent: it is the only row that carries no run, and any other
such row is a failure too. Sends go one at a time, so the replay keeps the order of the
recording and not its pauses. A job the campaign recorded as refused stays refused, and
sends nothing.

The source is never written: everything new goes under the new tag, and records and
ground truth are copies. The stack stays up for `campaign-finish`, so a replay runs with
`uv run --directory python --locked orrery-reality`, not through `just reality`, which
removes its stack on exit. Stop it with `orrery-reality down`. Run all of it with
`ORRERY_REALITY_RELEASE=1`. A rerun skips what is done, and redoes a job whose workspace
this stack does not have; `campaign-finish` goes on from its last stage the same way.

`campaign-versus --from field --tag field-linux` then sets the two side by side, job by
job and layer by layer, into `compare/<tag>/versus-<source>.json`. The real cases hold the
same bytes, so each difference gets a cause from `versus.CAUSES`: a product fix, the
replay itself, a field the product added, or something the source never measured. A
difference no cause explains fails the command. A number that moved is held to the bytes:
`numbers` counts how many of the new and of the old values the wire states.

A judge is orrery's own `llm_judge` through the chat bridge, on a backfilled rule. Nobody
judges its own work: Luna judges Haiku, Terra judges Luna, and Haiku judges Terra's first
repeat while its run cap allows, then Luna. Its verdict is compared with what the sandbox
says (`expected` in `judge.json`) and reported, not asserted. `campaign-finish --judge
WORKER=JUDGE`, once per model, replaces that assignment for one campaign and refuses a
model judging itself.

A session is one trace per turn with one thread. Claude gets each message when the turn
before it has ended: messages queued at once fold into a single turn. Codex gets one
process per turn through `exec resume`, whose `turn.completed` counts the session so far.

A killed process sends nothing more. On the LangSmith channel what never ended was posted
and never patched, and on the OTel channel, which exports a span when it ends, it never
left the process. Both are checked as such, and a channel where nothing arrived says so
in a `no-traffic-*` file in its run directory.

Sub-agents: Claude's calls and tools carry `parent_tool_use_id`, and their usage exists
only as start-of-stream placeholders on `assistant` events, so a sub-agent's output
tokens are low by design of the stream. `--json` of Codex hides a spawn: the child thread
is found by `parent_thread_id` in the rollouts, and its work hangs under the `wait` item.

In `parent-child` a real second process (`child.py`) joins the parent's trace by
`langsmith-trace` and `baggage` on the LangSmith channel and by `traceparent` on the OTel
channel. The native channel gets `TRACEPARENT` in the CLI's environment.

## Corpus

Real wire bytes are a regression suite that costs no model run. `corpus prove` resends
every real case of a comparison, byte for byte with only the workspace header changed,
into an empty stack, and compares reads and oracle verdicts with what the run produced.
Projects are created with the ids the bytes name. A `campaign-reverify` replay that
`campaign-finish` never closed, because its judges would spend model runs, has no
`index.json`: its proof takes every real case in its `cases/`.

`corpus build` scrubs a few runs into [`corpus/`](corpus/). The scrub is a same-length
byte substitution on the decoded body, so multipart lengths, protobuf framing and the
size of every string stay as the producer wrote them, and a body that came compressed
is compressed again as a stream with no declared size. Home paths, emails, session,
account and message ids go; run and trace ids stay. The project id in OTLP spans
becomes a placeholder that a replay binds to its own project.

Each fixture stores digests of everything orrery reads back. `just reality corpus
verify` and `pytest reality/tests/test_corpus.py -m e2e` compare them on a clean
workspace, and the second runs in `just e2e`. A digest change means orrery reads back
something else: find out why, and regenerate with `corpus refresh` only if that is
right. It rereads the committed wires, so it needs no raw run. `corpus build` makes
fixtures from a comparison: a subset row named with `{tag}` comes from the one being
built, and any other is pinned, so a new campaign adds to the corpus and leaves those
wires alone. Fixture runs keep their recorded times, so a stack replaying them sets
`ORRERY_INGEST_MAX_START_AGE_DAYS`.

## Sandbox

Each run gets a fresh `target/real-llm/sandbox/run-*` that is its own git root. That is
where it starts and writes, not a wall around what it reads. Claude gets an explicit tool
list and allow rules scoped to `./**`, never a permission bypass, and a real run confirmed
that a write to `../` is refused, but the 10 scenarios with a `Bash(...)` rule such as
`Bash(python3 *)` or `Bash(cat *)` can read any path the user can. Codex's `read-only` mode
reads the whole disk.
`CLAUDE_CODE_DISABLE_CLAUDE_MDS` and `CLAUDE_CODE_DISABLE_AUTO_MEMORY` are required:
without them CLAUDE.md discovery walks up into this repository, and a real run read
`AGENTS.md` from there, because those files skip the read permission check. Codex
uses `--sandbox workspace-write` or `read-only`. Ground truth lists any tool call that
named a path outside the sandbox, absolute, `~` or `../`, whatever became of it.

On Linux Codex's sandbox is bubblewrap, which must configure a network namespace. Where
`kernel.apparmor_restrict_unprivileged_userns` is 1, as on Ubuntu by default, that fails
with `bwrap: loopback: Failed RTM_NEWADDR`. The run then exits 0, every shell call and
write fails, and the model reports it in a sentence, so the driver asks first: `codex
sandbox` runs a command with no model, and a scenario with steps is refused before
anything is reserved. A scenario without steps needs no tools, so judges and bridged
calls still run.

The owner approved the fix on 2026-11-07: `scripts/setup-codex-sandbox.sh` installs
bubblewrap and Ubuntu's stock `bwrap-userns-restrict` AppArmor profile and leaves the
sysctl alone. Both sit on the root disk, so run it again after an instance is replaced.

## Channels

| Channel | Producer | Wire |
| --- | --- | --- |
| `langsmith` | the real `langsmith` client, from what the CLI reported | multipart, plain or zstd: the SDK picks by a race |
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
| `case.json` | a compared run's workspace and project ids, which a replay needs |

The oracle is not modified. `predict.py` narrows a real operation to the declared
subset of its live normalizer and counts everything removed. On OTLP that is the string
and integer attributes a rule of data-model reads (`span_mapping.read_by_contract`): a
name no rule reads reaches only the raw attributes, so it is dropped, and a name a rule
reads stays, so the oracle models it or refuses the span. A difference in a field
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
`tests/test_regressions.py` holds the product findings, strict xfails until they are
fixed and ordinary regressions after, and needs a running orrery (`just e2e`).
