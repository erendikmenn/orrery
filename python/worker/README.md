# orrery-worker

The orrery evaluation worker: leases jobs from orrery's job queue through
the worker API, runs them, and reports their results. It never connects to
Postgres or ClickHouse and never holds a provider key: its LLM calls go
through orrery's LLM proxy with the leased job's key
(`docs/adr/0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md`).

```sh
ORRERY_WORKER_URL=http://127.0.0.1:8484 \
ORRERY_WORKER_TOKEN=orrw_... \
uv run --directory python orrery-worker
```

`orrery --role all` starts and supervises one itself when
`ORRERY_WORKER_COMMAND` is set (`just run` does;
`docs/adr/0015-local-mode-supervises-the-python-worker.md`). Elsewhere,
create a token with `orrery admin create-worker-token --name <fleet>`.

| Setting | Default | |
| --- | --- | --- |
| `ORRERY_WORKER_URL` | `http://127.0.0.1:8484` | orrery's base URL |
| `ORRERY_WORKER_TOKEN` | (required) | the worker token, `orrw_...` |
| `ORRERY_WORKER_ID` | `<host>-<pid>` | this process, unique among those sharing the token |
| `ORRERY_WORKER_CONCURRENCY` | `4` | jobs run at once (1 to 32) |
| `ORRERY_WORKER_KINDS` | every kind it has a handler for | comma-separated job kinds |
| `ORRERY_WORKER_LEASE_SECONDS` | `60` | lease length; heartbeats every third of it |
| `ORRERY_WORKER_WAIT_SECONDS` | `20` | how long a lease request long-polls |
| `ORRERY_WORKER_SHUTDOWN_GRACE_SECONDS` | `10` | how long jobs in flight may finish on SIGTERM before they are released |
| `ORRERY_WORKER_HTTP_TIMEOUT_SECONDS` | `30` | worker API calls |
| `ORRERY_WORKER_LLM_TIMEOUT_SECONDS` | `150` | one call through the LLM proxy |
| `ORRERY_WORKER_LOG_FORMAT` | `text` | `text` or `json` (stderr) |
| `ORRERY_WORKER_ALLOW_WEAK_CODE_SANDBOX` | `false` | run code evaluators where the kernel cannot isolate their network (below Linux 6.7, not Linux); refused there otherwise |

Job kinds register their handlers on a `Registry`
(`orrery_worker.registry`); this package runs `credential_check` and
`evaluate_run` (`orrery_worker.kinds.evaluate_run`,
`docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`): it
reads the evaluator revision, the run and its reference example with the
job's key, runs an LLM-as-judge through the proxy
(`orrery_worker.evaluators.judge`) or Python code in a separate
`python -I` process with an empty environment, a temporary directory,
CPU, memory, file and wall-clock limits and, on Linux 6.7 and later, no TCP
or Unix sockets, nor UDP where the host allows an empty network namespace
(`orrery_worker.evaluators.sandbox`, ADR 0043; not a security boundary), traces the execution into the `evaluators`
project and writes the feedback. Logs carry job ids, kinds, attempts and
outcomes, never payloads, prompts, completions or keys.
