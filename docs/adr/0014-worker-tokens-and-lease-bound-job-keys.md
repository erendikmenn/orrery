# 0014. Worker tokens and lease-bound job keys

- **Status:** Accepted
- **Date:** 2026-10-29

## Context

The Python eval workers reach orrery only over HTTP
([ADR 0004](0004-postgres-for-metadata-and-the-job-queue.md)). They need
two kinds of access:

1. to the **worker API** (lease, heartbeat, complete, fail), which hands
   out jobs of every workspace: a credential that is not scoped to one
   workspace;
2. to the **normal APIs** for each job's own reads and writes (the run it
   evaluates, the reference example, its own trace, its feedback, the LLM
   proxy of [ADR 0013](0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md)),
   which must stay inside the job's workspace and inside what the job
   needs.

The first design used one shared secret, `ORRERY_WORKER_TOKEN`, set on
every `api` process and every worker, and described job keys as signed
tokens. A shared secret cannot be revoked for one worker fleet without
rotating it everywhere at once, appears in every worker's environment, and
cannot say which fleet leased a job. A signed job key needs a signing key
shared by every process that checks it (the `ingest` role checks job keys
on LangSmith ingest too), and stays valid until its expiry even after the
lease it belongs to ended.

## Decision

- **Worker tokens** are stored like API keys
  ([architecture section 7](../architecture.md#7-tenancy-and-auth)):
  `orrw_` and 12 random base32 characters (the public prefix), `_`, and 32
  random bytes in base64url; only the prefix and the SHA-256 of the secret
  are stored, in `worker_tokens`, with a name, creation, last use and
  revocation times. `orrery admin create-worker-token --name <name>`
  prints a token once; `list-worker-tokens` and `revoke-worker-token
  --id <id>` manage them. A worker token is accepted only on
  `/api/v1/worker/jobs/...`; an API key is not accepted there, and a
  worker token nowhere else. Revocation takes effect at once in the
  process that revokes, and within the cache lifetime (10 s) elsewhere.
  The `ORRERY_WORKER_TOKEN` server setting is removed.
- **Leases name the fleet.** A lease's `locked_by` is the worker token's
  id and the worker's own id, so a heartbeat, completion or failure with
  another token never matches the lease (fencing by `locked_by` and the
  attempt number, migration 0004).
- **Job keys are bound to one lease.** Each leased job comes with
  `orrj_<job id, 32 hex digits>_<attempt>_<secret>`, the secret 32 random
  bytes in base64url. The SHA-256 of the secret is stored on the job row
  by the lease, in the same statement that marks it leased. A presented
  key is checked against the row every time, with no cache: the secret in
  constant time, then that the job is still leased with that attempt
  before `locked_until`, and that its issuing worker token has not been
  revoked. This issuer check bypasses the worker authentication cache, so
  revocation ends job-key authority immediately. So a key stops working the moment its lease
  ends: on completion, failure, cancellation, expiry or a new lease of
  the job. Any process with Postgres can check a key; there is no signing
  key to share.
- **Job keys carry grants.** When orrery enqueues a job it stores, with
  the job, what the job may do (`grants`): the runs (and traces) it may
  read, the examples it may read, the trace it may write and the project
  it may write it into (its evaluator run tree in `evaluators`, or its
  target run in its experiment), the runs it may score (with the job's
  deterministic feedback ids, data model 3.2), and the credential and
  model it may call through the proxy. Endpoints refuse job keys (403)
  unless they are among those a job needs, and those check the grants
  before reading or writing anything, so a job key cannot learn whether
  something outside its grants exists. A job key acts only in its job's
  workspace; another workspace's ids are 404 like for any key. Trace
  writes check both supplied hints and the fully resolved trace identity
  (including cache/storage fallback for PATCHes without `dotted_order`).
  A forbidden resolved identity rejects the whole request before archiving
  or writing any of its run events, across single, batch and multipart ingest.
- **Feedback reconciliation.** A job key may also delete its own deterministic
  feedback through `DELETE /api/v1/feedback/{id}?key=<feedback key>`. The
  server checks the id derived from that key and the job's idempotency key
  before any lookup, then checks that stored feedback targets a granted
  run. A missing or mismatched key is 403; a missing owned entry is 404.
  This lets a successful retry remove stale entries without granting
  general feedback reads or deletes.
- **Local mode** provisions the supervised worker's token itself
  ([ADR 0015](0015-local-mode-supervises-the-python-worker.md)): an
  ephemeral token that exists only in the memory of the `all` process
  and the worker's environment, never in Postgres, accepted only by that
  process. Its lease issuer is `local:<public token prefix>`, not a shared
  `local` identity. Job keys issued by that token are accepted only by the
  process currently accepting that same ephemeral token; replacement or
  process restart ends their authority even before lease expiry.

## Consequences

- Each worker fleet has its own revocable credential, visible in
  `list-worker-tokens` with its last use; a leaked token is revoked
  without touching the others.
- A job key leaked from a worker is worth at most the job's own grants,
  in one workspace, until the lease ends (seconds to minutes).
- Every request with a job key costs one primary-key read of `jobs`;
  job keys are used a handful of times per job, never on the ingest hot
  path of ordinary clients.
- Endpoints that a job may call need explicit grant checks; adding one is
  an explicit decision, and every other endpoint refuses job keys by
  default.

## Alternatives considered

- **Keep the shared `ORRERY_WORKER_TOKEN`.** Rejected: no per-fleet
  revocation or attribution, and the secret must be distributed to every
  process.
- **Workspace API keys for workers.** Rejected: a worker serves every
  workspace, so it would need a key per workspace or a cross-tenant key.
- **HMAC-signed job keys.** Rejected: a signing key shared by every
  `api` and `ingest` process, and keys valid until their expiry rather
  than until their lease ends.
- **mTLS between workers and orrery.** Deferred: useful in AWS later, but
  local mode and simple deployments need a bearer credential anyway.
