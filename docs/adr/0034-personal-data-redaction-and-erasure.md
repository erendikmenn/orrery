# 0034. Personal data, attribute redaction and trace erasure

- **Status:** Accepted; amends [0006](0006-payload-offload-and-raw-event-archive.md):
  archived bytes may be replaced by the scrub below
- **Date:** 2026-11-08

## Context

A real exporter, Claude Code's native OpenTelemetry export, puts the signed-in
user's email and account ids (`user.email`, `user.account_id`,
`user.account_uuid`, with `user.id` and `organization.id`) on every span. Its
vendor lists no client switch for the email and tells users to filter it at
the telemetry backend. Orrery stored these attributes as received and served
them from `GET /api/v1/runs/{id}`. It had no contract for personal data, no
way to delete a trace and no workspace erasure. `orrery admin
shred-workspace-keys` destroys provider credential keys only.

Facts that shaped the design (decision RL-010 of the test campaign):

- The archive envelope is ignored field by field by an older binary, so a
  new envelope field alone cannot stop an old replay from restoring a value.
  The mapping-rules gate of replay is the only switch an old binary honours.
  A new archive protocol value makes an old reader fail the whole segment.
- A late span, a late `PATCH` and a deferred update can all arrive after a
  trace is deleted, and the deferred path writes an unresolved update to
  `default` after 60 seconds without knowing a project.
- Any API key can mint and revoke keys, so a role gate on destructive routes
  is worthless unless key management is gated too.
- LangSmith's published `POST /api/v1/runs/delete` takes `session_id` and
  `trace_ids` only and answers 200 with an empty body.
- A redacted value has no replay value, because replay may never restore it.
  Keeping it in the archive protects only against a bug in the redactor,
  which a short window covers.

## Decision

1. Everything a client sends is customer content and may hold personal data.
   Ingest never refuses a request for that reason.
2. OTLP ingest removes a small exact-key set of identity attributes before
   mapping, on by default and adjustable per workspace. Values are never
   inspected. The set is data (`docs/contracts/identity-attributes-v1.json`),
   shared by the Rust code and the oracle.
3. Redaction is recorded per archive record (`redacted_keys`), so replay needs
   no policy history. OTLP records carry mapping rules 6, so a binary older
   than rules 6 skips them rather than restore values. (Rules 6 also carry
   [ADR 0036](0036-number-fidelity-by-store.md)'s reported costs; both landed
   before any release with rules 6, so no further version is needed.)
4. The ack path never rewrites bytes. An offline scrub replaces archived
   records after a delay, behind a verification gate that re-decodes both
   versions.
5. Trace deletion is a synchronous tombstone and fence, then asynchronous
   physical removal. Tombstones live under `tombstones/v1/`, outside archive
   segments, and the `orrery-delete` archive protocol is reserved and never
   written.
6. Destructive operations need an `admin` API key or local mode. Job
   principals are refused. Only an admin creates or revokes an admin key.
7. Workspace erasure removes all workspace data and leaves a marker outside
   the workspace's prefixes. A worker re-applies markers after a restore.
8. Crypto-shredding keeps its narrow meaning: provider credential secrets
   only.
9. Retention stays a separate decision. It must reuse the deletion path and
   keep tombstones.

## Consequences

- Removed keys and deleted traces get an end date on disk without any
  retention setting.
- The archive is no longer strictly write-once, and a rewriter exists. The
  gate, the delay and off-path execution are what make that acceptable.
- Bucket versioning, object lock and blob backups hold copies outside
  orrery. Object lock is incompatible with the scrub; deploying it reopens
  this ADR.
- A replay by a binary older than this ADR honours no tombstones and must not
  be used after a delete. A delete issued during a rolling upgrade can race an
  older ingest process; the final delete pass covers rows, and replay covers
  records. `scripts/n1-replay-drill.sh` drives a built previous binary against
  an archive this build wrote: it skips the records of mapping rules it does
  not know and does not abort.
- API keys gain a role. Existing keys become `member` keys and cannot delete.
- The `attributes` field of OTLP runs no longer holds the removed keys and
  lists them under `attributes.redacted`.
- Legal wording (controller or processor roles, a DPA, formal deadlines) is
  still undecided; it is needed only before hosting third-party data.

## Alternatives considered

- **Contract text only.** Rejected: the email keeps spreading and nothing can
  be erased.
- **Rewrite the body before archiving.** Rejected: it puts a rewriter on the
  ack path and loses the originals if that rewriter has a bug. The same
  rewriter offline, with a gate and a delay, reaches the same end state.
- **Mask at read time.** Rejected: the data stays stored, and there is no
  reader to mask it from.
- **Per-workspace archive encryption.** Rejected for V1: a master-key unwrap
  in the ingest role conflicts with
  [ADR 0007](0007-byok-and-a-thin-openai-compatible-llm-adapter.md), key loss becomes
  archive loss, and it adds nothing per subject. The format does not block it
  later.
- **Value scanning (regular expressions or a model).** Rejected: never
  complete, costs payload fidelity and hot-path time, and invites an untrue
  claim.
- **Compaction of whole records without a rewriter.** Folded into the scrub
  as its whole-record case. Alone it is not enough: the email is on every span
  of the traces that stay.
- **Tombstones as `orrery-delete` records inside segments.** Rejected: replay
  must read them first, which inside segments means a full extra pass over the
  archive, and an older binary fails a segment holding an unknown protocol.
