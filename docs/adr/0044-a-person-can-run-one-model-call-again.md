# 0044. A person can run one model call again

- **Status:** Accepted
- **Date:** 2026-12-23
- **Extends:** [0013](0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md)
  (who may start an outbound LLM call; the egress path is unchanged)

## Context

A trace shows where an agent went wrong, and until now that was all: to try
a better prompt the reader had to go back to the agent's code and run the
whole thing again. The reader should be able to change what a model step was
told, there on the trace, and see whether the answer comes out right.

[ADR 0013](0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md)
lets two things call a provider: a leased job, through the proxy, and the
connection test. Neither fits. A job needs a queue and a running worker, and
its result is read by polling; the connection test sends a fixed message and
hides the answer.

## Decision

- **`POST /provider-credentials/{id}/chat`** makes one chat completion with a
  stored credential, from the `api` process, and answers with the first
  choice's message, its finish reason and the reported usage. The request is
  the provider's own: orrery reads the messages, the model and `stream`
  (refused), and sends the rest as given, as the proxy does, so a step runs
  again with the settings it had.
- **The egress path is the proxy's**: the same client, address checks,
  timeouts and response cap. The secret is decrypted for the call only.
- **Any key of the workspace may call it.** The same keys can already send
  any prompt with the credential through an experiment, so this opens
  nothing new. Keys of a leased job may not.
- **orrery keeps nothing of the call.** The messages and the answer are
  neither stored nor logged, and no run is recorded: the trace stays what the
  agent did. A log line and `llm_calls_total{caller="chat"}` carry the
  outcome. What the reader wants to keep, they keep as feedback.
- **A failed call is a 200 with `ok` false**, as for the connection test, with
  the provider's status and never its words.
- **Tools are passed on and not run.** A model that asks for a tool answers
  with that request, and the call ends there.
- **The credential's rate limits do not count it.** They pace jobs, and their
  reservations belong to a lease. One person's calls are few; a script that
  loops over this endpoint can use up the provider's own limit.

## Consequences

- One step can be tried again within seconds, without the agent's code, a
  worker or a queue.
- The steps after the changed one do not run again. That needs the agent's
  code, so it needs a replay the SDK takes part in; this endpoint does not
  stand in its way.
- An `api` process holds a connection for as long as the provider takes, up
  to `ORRERY_LLM_TIMEOUT_MS`.
- The request is a chat completion. A step recorded in another shape is sent
  as the messages it reads as, and what has no place in a chat completion is
  not sent.

## Alternatives considered

- **A job of a new kind.** Paced and counted like the others, but it needs a
  running worker and a poll for an answer a person is waiting for.
- **An experiment with one example.** It works today, and leaves a dataset, an
  example and an experiment behind for every attempt.
- **Recording the call as a run.** It would put model calls the agent never
  made into its project's statistics.
- **Calling the provider from the browser.** The key would leave the server.
