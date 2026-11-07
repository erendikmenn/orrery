# Shared ledger v1

UTF-8 JSON Lines. Every line has `v: 1`, `kind`, `req` (the client's
`x-request-id`), `attempt` (positive integer), and `data`. `(req, attempt)`
identifies one send, including retries with identical bytes. It is distinct
from the server's UUIDv7 archive request ID.

- `request`: method, path, protocol, workspace, scenario, process, send time in
  epoch microseconds, base64 exact wire body, byte length, SHA-256, safe headers.
- `operation`: decoded index, kind, expected acceptance/rejection, `fields`
  containing `blake3:<64 lowercase hex>` or explicit null. Optional `model`
  carries normalized identity and full synthetic values for standalone repros.
- `answer`: HTTP status (null for a transport failure), acknowledgement time,
  body, safe headers. One per server answer; absence preserves interrupted sends.
- `observation`: layer L0–L15 plus evidence for a report. Observed data is never
  substituted for model expectations except the documented server-assigned fields.

`ledger.encode/decode` validate individual records; `ledger.attempts` validates
joins, rejects duplicate indices/answers, and projects them into the campaign's
RB 1.2 request-attempt format with `ops`, `status`, `latency_us`, and `acked`.
A 2xx or single-create 409 acknowledgement is distinct from an individual
operation being accepted: batches can drop invalid operations and still return 202.
A trailing send without an answer remains unacknowledged.

Only transport metadata on an explicit header allowlist is retained. Credentials
and cookies are excluded. Bodies and arbitrary model data are **not automatically
redacted**: producers must supply synthetic/scrubbed content and scan artifacts
before sharing. Keeping exact wire bytes and silently modifying payloads would
make the archive conservation proof invalid. Real secrets must never be ledger
payloads. No live credentials are needed by this package's unit tests or demo.

An archive envelope is verified independently from data-model 8.4 framing, then
adopted through `Envelope.validate_observation` using measured send/ack bounds
and the previous sequence end for the same node. The frame reader defaults to a
256 MiB decoded segment/body resource limit, configurable by its caller; this is
an oracle resource bound, not a server acceptance assertion. It requires exactly
one checksummed zstd frame and checks workspace/receive-hour consistency.

## Deletion transitions

`model/rules.py`, `model/queue.py` and `model/annotation.py` predict what a
dependency's deletion does ([data model 12.1](../../docs/contracts/data-model.md#121-deletion-fences-and-retained-history)):
a running backfill ends `done` with `target_deleted`, queued work ends and can
no longer be retried while a leased job may finish, and a deleted project's
items leave counts, `next` and submission. The rule and annotation live domains
drive these transitions at the end of a sequence, on the sequence's own project.
The models are sequential: an unobserved race is linearized to one order, so
they say nothing about which order a real race took. Both orders are covered by
the integration tests, not here.
