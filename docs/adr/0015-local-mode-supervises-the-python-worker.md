# 0015. Local mode supervises the Python worker

- **Status:** Accepted
- **Date:** 2026-10-29

## Context

Local mode is meant to be one command
([architecture section 1](../architecture.md#1-goals-and-non-goals)), but
evaluations need a Python worker process (`orrery-worker`) next to
`orrery --role all`. The open question of architecture section 4 was
whether the `all` role should supervise that worker or whether
`just run` should start both.

Starting both from a script leaves the worker running when orrery stops
(or the other way around), needs the worker's credential to be created
and passed by hand, and repeats the same logic in `just run`,
`scripts/e2e.sh` and every developer's own setup.

## Decision

- **`orrery --role all` supervises one local worker** when
  `ORRERY_WORKER_COMMAND` is set: it runs the command with `/bin/sh -c`,
  in a process group of its own, with standard output and error inherited.
  Split roles (`api`, `ingest`, `worker`) never spawn workers; in a
  deployment, workers are their own deployment.
- **Its own credential.** The `all` process mints an ephemeral worker
  token at startup
  ([ADR 0014](0014-worker-tokens-and-lease-bound-job-keys.md)), held only
  in memory, and passes it and the URL of its HTTP listener to the child
  as `ORRERY_WORKER_TOKEN` and `ORRERY_WORKER_URL`.
- **A scrubbed environment.** The child does not inherit orrery's
  secrets or provider keys: every `ORRERY_*` variable except
  `ORRERY_WORKER_*` settings (`ORRERY_WORKER_COMMAND` itself is removed
  too), every `AWS_*` variable, `DATABASE_URL`, and every variable whose
  name ends in `_KEY` (`OPENROUTER_API_KEY`, `AWS_SECRET_ACCESS_KEY`),
  `_TOKEN`, `_SECRET` or `_PASSWORD` is removed. The worker needs no provider
  key: its LLM calls go through orrery's proxy
  ([ADR 0013](0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md)).
- **Restart with backoff.** When the worker exits, it is started again
  after 1 s, doubling up to 60 s while it keeps failing; a run of more
  than 60 s resets the delay. Exits and restarts are logged with the exit
  status, never the environment.
- **Forwarded shutdown.** On SIGTERM or Ctrl-C, orrery first sends
  SIGTERM to the worker's process group and waits for it (at most a third
  of `ORRERY_SHUTDOWN_TIMEOUT_MS`), while the HTTP server still serves, so
  the worker can finish or fail and release its jobs; then it kills what
  is left and shuts its own servers down as before, within the rest of
  the timeout. Unless the environment sets it, the worker's
  `ORRERY_WORKER_SHUTDOWN_GRACE_SECONDS` is half of that wait, so it
  releases its unfinished jobs before it could be killed.
- `just run` and `scripts/e2e.sh` set `ORRERY_WORKER_COMMAND` to the
  locked `orrery-worker` of `python/`.

## Consequences

- `just run` is the whole local system; stopping it stops the worker,
  and the worker never outlives orrery or holds a credential that
  outlives it.
- The supervisor is a few hundred lines in `orrery-server`, unit-tested
  with plain shell commands, plus the end-to-end suite that runs the real
  worker under it.
- A worker started outside supervision (a second terminal, another
  machine) needs a worker token from `orrery admin create-worker-token`.

## Alternatives considered

- **`just run` starts both processes.** Rejected: two lifecycles to keep
  in step in every script, and the worker's credential has to be created
  and passed outside orrery.
- **Run the evaluators inside the Rust process.** Rejected by
  [ADR 0002](0002-rust-data-plane-python-eval-workers-react-ui.md): the
  evaluator runtime is Python.
- **A general process manager (honcho, overmind, systemd units).**
  Rejected: another tool to install, and none of them can provision the
  worker's token.
