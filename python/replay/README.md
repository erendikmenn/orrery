# orrery-replay

Runs an agent again from an edited step of its orrery trace. The steps before
the edited one are answered from the trace, the edit is applied, and the rest
runs into a new trace next to the original. Why it works this way is in
[ADR 0045](../../docs/adr/0045-replay-an-agent-from-an-edited-step.md).

## Use

It is not on a package index yet. Install it into the agent's own environment
from a checkout: `uv pip install <orrery>/python/replay`. It needs the LangSmith
SDK, which brings `orjson`. Version 3.13.0 of that has known memory errors and no
fixed release yet
([ADR 0046](../../docs/adr/0046-accept-an-advisory-with-no-fix-for-a-limited-time.md)).

Choose "Run the agent from here" on a step of the trace page, change it, and run
the command you get where the agent runs, with the environment it has there:

```sh
orrery-replay <replay id> my_agent:run --allow search
```

It calls `my_agent.run` with the inputs the trace's root recorded. orrery is
found through `LANGSMITH_ENDPOINT` and `LANGSMITH_API_KEY`, as the agent finds
it. An agent that is not one function with JSON arguments is called by your own
code instead:

```python
import orrery_replay  # before the agent's modules

import my_agent

with orrery_replay.replay("<replay id>", allow=["search"]) as replay:
    my_agent.run(my_client, "Where is order 7?")
print(replay.trace_id, replay.steps)
```

## What runs

- **Before the edited step** nothing runs. A step has to match the recorded one,
  by its inputs; `--by-order` matches by name and order when the inputs never
  repeat, such as a prompt with the time in it.
- **After it**, model calls run, and so do functions that only held other steps
  in the trace.
- **A tool runs only with a yes:** `--allow <name>`, or an answer in the terminal,
  which shows the call. Without one, a call that equals a recorded one gets the
  recorded result, and any other stops the replay before the tool's code.
- **Code that no step traces runs again** in every function that holds the edited
  step. A database write there happens twice, and the helper cannot see it.

The new trace goes to the project `<project> replays`, never to the original's.
Each of its steps carries `orrery_replay` in the metadata: `recorded`, `edited`,
`ran` or `stopped`.

| Exit status | Meaning |
| --- | --- |
| 0 | The agent finished; its result is on standard output |
| 1 | The agent itself failed after the edited step |
| 2 | The replay could not start, or never reached the edited step |
| 3 | It stopped at a step, which is named with the reason |

## What it covers

Functions under LangSmith's `@traceable`, sync and async, and OpenAI chat
completions through `wrap_openai`. It names the steps it cannot answer before
anything runs: streamed answers, Anthropic, OpenAI's Responses API and
`parse()`, functions with `process_outputs`, `with trace(...)` blocks, and
traces recorded by LangChain or over OTLP. After the edited step, model calls of
any provider run.

A value comes back as the function's return annotation says. Without one the
agent gets the JSON.

## Tests

`uv run --directory python pytest replay` needs no orrery.
`python/e2e/tests/test_agent_replay.py` (`just e2e`) runs the command against a
real one. The model is always a server of the test.
