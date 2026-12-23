# 0045. Replay an agent from an edited step

- **Status:** Accepted
- **Date:** 2026-12-23
- **Extends:** [0044](0044-a-person-can-run-one-model-call-again.md) (which runs
  one step again and leaves what comes after it open)

## Context

A reader can change one model step of a trace and see its new answer. They
cannot see what the agent would have done with that answer, and that is what
tells them whether the change fixes it.

The steps after the changed one are the agent's own code: which tool it calls,
what it does with the result, when it stops. orrery does not have that code, so
the replay has to happen where the agent runs. The trace holds what every
earlier step answered, so those steps need not run again.

Two facts of the LangSmith Python SDK (0.14.13) shape the answer. A trial
against a local provider showed both:

- `@traceable` and `wrap_openai` go through one public function,
  `langsmith.traceable`. Wrapped, it sees each step's name, type, inputs and
  parent before the step's code runs, and can answer in its place. The agent's
  code does not change.
- A tool decorated before that wrapping was in place ran unnoticed. Every step
  also builds a `RunTree`, and a check there stopped it before its code ran.

## Decision

A small Python package, `orrery-replay`, runs the agent again in the user's own
process. It answers the steps before the edited one from the trace, applies the
edit, and lets the rest run into a new trace.

**How it is used.** On the trace page the reader edits a step and gets one
command to run where the agent lives:

```
orrery-replay <replay id> my_agent:run --allow search
```

The helper reads the trace, imports `my_agent`, and calls `run` with the inputs
the trace's root recorded. It finds orrery through the SDK's own
`LANGSMITH_ENDPOINT` and `LANGSMITH_API_KEY`. An agent that is not one function
with JSON inputs puts `with orrery_replay.replay(id, allow=[...]):` around its
own call, and imports `orrery_replay` before the agent's modules. Provider keys
stay in that process; orrery makes no outbound call.

**What can be edited.** A step's `inputs` or its `outputs`: a model's messages
or its answer, a tool's arguments or its result. Changed inputs replace the
arguments of the same name, and the step runs. Changed outputs are the step's
answer, and it does not run.

**Which steps run.**

| Step | What happens |
| --- | --- |
| Holds the edited step (the agent, a loop turn) | Its code runs |
| Began before the edited step and does not hold it | Answered from the trace, whole, whatever its type |
| The edited step, with changed outputs | Answered with them |
| The edited step, with changed inputs | Runs with them; anything but a model call needs a yes |
| After it: a model call | Runs |
| After it: a function that in the trace only held other steps | Its code runs |
| After it: anything else (a tool, a retriever, a function with nothing traced inside, or one the trace does not know) | Needs a yes |

**A yes is given where the agent runs, never by orrery.** `--allow <name>` in
the command, or an answer in the terminal, where the helper shows the call and
its arguments. The page writes the `--allow` parts from what the reader ticks,
all off at first, and orrery does not store them: no other member of the
workspace can decide what runs on someone's machine. Without a yes, a call that
equals a recorded one not used yet gets the recorded result. Any other stops the
replay.

**Matching.** A live step matches a recorded one under the same matched parent,
with the same type, name and inputs, compared as JSON. Among equal ones the
earlier goes first. So parallel calls match whatever order they start in.

**Divergence.** Before the edited step, a call that matches nothing stops the
replay, and the helper says which step and what is different. An agent that puts
the time in its prompt differs on every run; `--by-order` matches by name and
order alone and marks each step it answered so. After the edited step nothing is
expected to match.

**A stop is final and is not a failure.** It is raised as a `BaseException`, so
an agent that catches `Exception` around its tools does not swallow it, and once
stopped every later step stops too. The step that stopped is marked, with the
reason, and carries no error.

**It refuses rather than guesses.** Before anything runs, the helper checks that
it can give back every answer it will need, and names those it cannot. A step it
did not wrap (a `with trace(...)` block, one decorated by a copy it did not
reach) stops the replay before its code runs. Values are rebuilt from the
function's return annotation; without one the agent gets the JSON.

**The first version covers** functions under `@traceable`, sync and async, and
OpenAI chat completions through `wrap_openai`. It refuses a trace that needs a
streamed answer from the record, Anthropic (its recorded answers are flattened)
or the Responses API, and traces recorded by LangChain or over OTLP. A recorded
failure comes back as the helper's own exception with the recorded text.

**What orrery stores.** One new resource, written once:

- `POST /replays` with `trace_id`, `run_id` and `inputs` or `outputs`;
  `GET /replays?trace_id=`; `GET /replays/{id}`; `DELETE /replays/{id}`. Any key
  of the workspace may use them; a leased job's key may not.
- The edit is kept as JSON text in Postgres, at most 1 MiB with its request. It
  is customer content, so it goes when its trace is deleted or its workspace is
  erased ([0034](0034-personal-data-redaction-and-erasure.md)).

**Where the new trace goes.** Into a project of its own, `<project> replays`,
which `POST /replays` creates and names in its answer. The original's
statistics, threads and evaluator rules do not see it, which is why 0044
recorded nothing. Its root carries `orrery_replay_id` and `orrery_replay_of` in
the metadata, and each step `orrery_replay`: `recorded`, `edited`, `ran` or
`stopped`. The page finds the traces of a replay by that id with `queryRuns`. An
answered step reports no usage, so the new trace's cost is what the replay cost.

**The page.** A replay has its own address under the trace: the original on the
left, the replay on the right, the two final answers first, then the steps from
the edited one on, each with its word. The verdict can be given on the new
answer. Until a trace arrives it shows the command and waits.

## Consequences

- The reader sees how the whole agent behaves after a change, without a deploy
  and without touching the agent's code. Only the model calls from the edit on
  are paid for.
- The reader needs the agent's code and its environment. Someone with only the
  page can still use 0044 for one step.
- **Code outside traced steps runs again** in every function that holds the
  edited step. A database write there, with no `@traceable` around it, happens
  twice, and the helper cannot see it. The command says so before it starts.
- A model call that lets the provider run tools on its side runs them.
- An agent whose code changed since the trace may no longer match, and stops.
- The new trace holds copies of the original's answers. Like examples made from
  a run, it stays when the original is deleted, and is deleted as a trace of its
  own.
- The helper leans on public names of the SDK (`traceable`, `RunTree`,
  `get_current_run_tree`, `tracing_context`), on its JSON encoder, which is
  private, and on every step building a `RunTree`. Its tests run against the
  pinned version, so an upgrade that breaks it fails there.
- One process replays one trace at a time.
- **Installing the helper brings `orjson`**, through the SDK, and gives it values
  of the trace. An agent the helper can run has `orjson` already, perhaps in
  another version. [0046](0046-accept-an-advisory-with-no-fix-for-a-limited-time.md)
  accepts the vulnerabilities of `orjson` 3.13.0 only where orrery does not ship
  it, and its test looks at what the worker installs, not at the helper.
  Publishing the helper has to wait for a fixed `orjson`, or for a person to
  decide again there.

## Alternatives considered

- **Replay the provider's HTTP calls through a proxy.** Works for any language,
  but sees only model calls. Every tool would run again.
- **The user wraps each tool and client by hand.** No reliance on how the SDK
  works inside, but each agent has to change, and a tool someone forgot runs
  without a word.
- **orrery runs the loop itself**, calling the model and asking the reader for
  each tool's result. Needs none of the user's code, and shows a loop that is
  not the user's agent.
- **A framework's own checkpoints**, such as LangGraph's. Good where they exist,
  and only there. They can become one more way to answer a step later.
- **The edit in a file or in the command**, with nothing stored. No new table
  and nothing to erase, but a conversation does not fit in a command, and a file
  has to be carried from the browser to where the agent runs. It also leaves no
  way to a helper that waits for replays and starts them when the reader presses
  the button.
- **The helper reports its traces to orrery.** A second record of what the trace
  already says, to be kept in step with deletion and archive replay.
- **The new trace in the original's project.** One list for everything, and
  token counts, thread turns and paid evaluator runs from traffic no user sent.
- **Every tool runs unless it is marked unsafe.** The mistake it invites is a
  second email.

## Later, and not blocked by this

LangChain and LangGraph, Anthropic, the Responses API and streamed answers from
the record; the JavaScript SDK; a helper that waits for replays, so the page
needs no command.
