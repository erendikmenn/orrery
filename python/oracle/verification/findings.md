# Domain continuation findings and scope

All model observations use contracts, approved decisions, the oracle's own
sources, runtime schema/HTTP/archive observations and runner discovery. Product
implementation and other test bodies were not read. Registry tools and its
README were used under the coordinator's explicit exception.

## Findings

- **F-007, product bug (coordinator-owned):** a feedback ID's creation time
  changes after deletion and recreation. `repros/F-007.json` is the minimized
  three-action reproduction. The model retains the original timestamp; both
  HTTP APIs and the raw-row audit report this known divergence. Every other
  comparison continues. Known checks cannot become the first failing boundary
  of an unrelated failure. Product source was not changed.
- **Oracle enqueue-observation race, model bug, fixed by 430e529:** two
  concurrent operations suffice: enqueue an evaluation and lease it before
  the enqueue response is assembled. The response legitimately says `leased`.
  The deterministic barrier regression is
  `live/tests/test_domain_runner.py::test_enqueue_observation_cannot_race_another_broker`.
  The live trace is `x3b-queue/2026203042/`; the minimized schedule requires
  concurrency, not a longer action list. Broker locking now protects the
  enqueue observation, and later broker leases are adopted before actions.
- **Rule visibility deadline, model bug, fixed by 1c20466:** the original
  six-second bound ignored the documented late-visible settle window.
  `x3-rule/2026103000/` retains the observed missing-job trace under mixed
  load. The adapter now permits 120 seconds plus the two-second tick and
  two-second campaign slack, and records use of the settle window. The
  original twelve-run live trace was not reliably minimized before the
  overloaded pilot was stopped; no minimized product-bug claim is made.
- **Unqualified SQL table, model/probe bug, fixed by 611cf8e:** one read of
  `domain_feedback` failed because the probe connection has no default
  ClickHouse database. The corrected adapter explicitly names `orrery`.
- **Continuous config normalization, model/probe bug, fixed by 611cf8e:**
  one config PUT and one SQL read exposes an extra empty `categories` list.
  The audit compares the continuous config's semantic fields (type/min/max).
- **Attachment validation status, model bug, fixed by 611cf8e:** create an
  example without attachments, then multipart PATCH it with
  `attachments_operations={"retain":["missing"]}`. LangSmith correctly
  answers 422, not the adapter's original 400 prediction. The named dataset
  edge case also verifies no version is committed on rejection.
- **Tombstone observation, model/probe bug, fixed by cbe1ede:** create and
  delete one feedback row. `FINAL` hides its deletion marker. The adapter
  now selects maximum versions from raw rows itself and checks equal-version
  duplicates for identical content. Its regression retains a deleted row
  despite an older live version and duplicate physical copies.
- **Audit decimal serialization, model/report bug, fixed by c5c1e74:** one
  SQL score with a fractional lexeme in a trace report was sufficient to
  make stdlib JSON encoding fail. Reports now use the oracle's exact-number
  encoder. `internal-third` retains the failure log and operation plan;
  `internal-fourth` and `internal-samples` retain successful reruns.

- **Backfill completion deadline, model bug, fixed by 7743c1a:** unlike the
  fresh/settle scan window, backfill has no six-second completion promise.
  The excluded `x3c-rule` trial completed 575 sequences (525 passing, 50
  reporting a still-running backfill). The zero-run, seven-second regression
  `test_backfill_running_after_six_seconds_is_not_a_divergence` is the
  minimized oracle reproduction. Backfill completion now has an explicit
  124-second scenario budget, not a claimed service SLA.
- **Failure-storm handling and missing attempted inputs, model/driver bugs,
  fixed by 04bad34:** transport failures previously had no wire-attempt entry
  and were automatically labeled model bugs. The runner now records the
  attempt before sending, safe exception types/OS error numbers, and leaves
  classification to triage. A failure budget stops new submissions while
  preserving all in-flight results. Unit regressions reproduce one failed
  request and a failed 100-sequence campaign that must stop after at most
  five in-flight sequences with two workers.

**Unattributed availability incident (not counted as semantic volume):**
`x3d-rule` completed 4,075 sequences, of which 341 passed and 3,734 failed.
Client connections failed and the service reported ClickHouse unreachable
around 2026-10-29 18:17:47–18:17:49 UTC. The owned server and all three
containers stayed running and readiness recovered. No fault was injected by
this agent. The root cause is unconfirmed; it cannot honestly be assigned to
product code, the model, or a contract gap from this evidence. Its traces and
503 responses are retained. No deterministic minimized product reproduction
was established. The original connection failures lack raw attempted inputs;
04bad34 fixes that loss for future failures. The entire trial is excluded
from the meaningful-sequence target, and Rule volume was restarted with
16 workers. This incident remains an investigation item for the coordinator.

The temporary boundary-label test typo in commit 1c20466 was corrected by
new commit a1c1801; history was not rewritten. That intermediate commit's
new regression failed, contrary to the every-commit-green requirement.
Subsequent package checks and full `just check` are recorded separately.

## Adapter decisions and limits

The live normalized native-feedback archive puts `version` beside `feedback`.
The prose describes a complete feedback row including its version. The adapter
accepts either location and verifies it against the archive envelope's sequence
value; exact wrapper-layout conformance remains a documentation clarification.
This does not change the feedback model or the immutable timestamp prediction.

The volume lane is the isolated `orrery-w3` file-backed stack (T1), with host
ports 43123/43900/43532/43333/43484/43317. It does not establish the full campaign's
T2 S3 volume gate. No provider calls were needed: jobs use a scripted HTTP worker.

Internal samples verify selected raw feedback fields and deletion markers,
Postgres feedback configs/dataset counts and revisions/jobs/annotation items,
workspace canaries, accepted feedback archive conservation, absence of active
credential values in those records, archive-record and leased-job counter
deltas, and allow-existing replay equivalence of the selected feedback columns.
They are not a fresh-store reconstruction test and do not satisfy the campaign's
500-workspace replay gate, every-column trace replay, or log/request-id linkage.

Still unverified live: cross-process feedback-update races; full config/stat-cap
and filter-operator matrices; bulk cross-dataset writes/deletes; attachment
collision/security/header/large-payload boundaries beyond upload/rename and
missing-retain atomicity; every tenancy surface; provider bucket exhaustion and
run_after cascades; strict priority under sustained backlog; heartbeat racing
precisely with expiry; rule backfill held by queue depth and crash/restart
recovery; forced late-visible settle pickup; all named scenarios and semantic
coverage gates. Concurrent dataset commits verify strictly distinct millisecond
versions but do not inject an identical physical clock instant.

Historical report format limits: the first Feedback checkpoint at 80cf742
classifies F-007 separately in its runner summary, but its 1,159 detailed reports
still have legacy `fail` statuses for those checks. All of those failed checks
were verified to carry only F-007 notes; none was an unrelated failure.
The 2,123 later volume reports use `known_divergence` with no first failing
boundary. All 3,282 known cases retain their plan, oplog, JSON and HTML report.
The final minimized repro uses the corrected format; see `F-007-evidence.json`.
Original historical artifacts were not rewritten. The generic report's `repro.mode`
field still says `offline` for domain reports; their supplied command requires
the live stack and a clean tree. Offline mode is not claimed for those commands.
