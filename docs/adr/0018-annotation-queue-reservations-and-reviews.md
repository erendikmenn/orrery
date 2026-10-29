# 0018. Annotation queue reservations and reviews

- **Status:** Accepted
- **Date:** 2026-10-29

## Context

Annotation queues let people review runs and threads with a rubric and
store their verdicts as feedback ([architecture section 2](../architecture.md#2-v1-scope),
area 6). The Postgres schema has existed since milestone 1
(`annotation_queues`, `annotation_queue_rubric_items`,
`annotation_queue_items`; [data model 12](../contracts/data-model.md#12-postgres-schema)),
and `api/openapi.yaml` sketched the orrery API. Open were:

1. How several reviewers work through one queue without reviewing the
   same item twice, and what happens to an item a reviewer opened and
   abandoned.
2. Who a reviewer is: orrery has workspace API keys and a local user,
   not user accounts yet.
3. How a review becomes feedback (ids, source, what it points at for a
   thread), and whether a review can be corrected.
4. The LangSmith SDKs' annotation-queue methods (create, read, list,
   update and delete queues; add runs by id or by key; list, read and
   remove queue runs; the queue's size) and `/feedback-configs`, which
   were P2 ([langsmith-compat 10](../contracts/langsmith-compat.md#10-annotation-queues-p1)).
5. What deleting a queue does to its items, its rubric and the feedback
   configs the rubric uses.

## Decision

**Reservations.** `POST /api/v1/annotation-queues/{id}/items/next`
reserves the oldest pending item that no unexpired reservation holds for
the reviewer (`reserved_by`, `reserved_until`, the queue's
`reservation_seconds`, 15 minutes by default) with `FOR UPDATE SKIP
LOCKED`, so concurrent reviewers never get the same item; a reviewer who
asks again gets the item they hold, its reservation extended. A
reservation that expired is free for the next reviewer. It is a POST:
it changes state. Submitting an item that another reviewer holds is
409; one whose reservation expired, or that nobody holds, may be
submitted by anyone. Reservation requests serialize on the queue row before
checking for an existing reservation, so simultaneous requests by the same
reviewer also return one item. Item selection uses a row lock and skips
items another transaction holds.

**Reviewers.** The reviewer is the name a request gives
(`reviewer`, 1 to 256 bytes), else the caller: `api-key:<key id>` for an
API key, `local` for the local user. Reviews record it as the item's
`reviewed_by` and as the feedback's `source_user_name`; the feedback's
`source_user_id` is the caller (`api-key:<key id>` or `local`). User
accounts will replace the fallback without changing the shape.

**Reviews.** A submission (`completed`, or `skipped`) carries scores for
rubric keys only (each at most once); a completed review must score
every required rubric item. A required continuous item needs a score;
a required categorical item needs a score or category value/label; a
required freeform item needs a score, a non-null value (nonblank when a
string), or a nonblank comment. A key alone, nulls, or a correction alone
do not answer a required item. Optional items retain normal feedback
validation. Each score is feedback of source type
`app` on the item's run (`run_id`, `trace_id`, its project and start
time) or thread (`project_id`, `thread_id`: thread feedback, data model
10), checked against the key's feedback config like any feedback, with
`source_metadata` `{"queue_id", "item_id"}` and a deterministic id
(UUIDv5 of `annotation:{queue}:{item}/{key}` in the namespace of job
outputs). Under accepted campaign decision D8, an item accepts one
submission: completed and skipped items return 409 on every subsequent
submission, even an identical retry. Corrections use the feedback API.
Deterministic IDs permit recovery from an interrupted, uncommitted submission. A skipped item accepts no
scores. A submission locks the queue and item rows, checks the reservation
and validates the whole review before writing any feedback. It holds those
locks across the bounded feedback write, preventing a second reviewer
from taking the item during that write. The feedback is written first,
then the item is marked
(`reviewed_at`, `reviewed_by`, reservation cleared): a failure between
the two leaves the item pending and a retry overwrites the same entries.
Project and feedback-config checks reuse the held Postgres connection;
config rows are share-locked in key order until the feedback write and
item update complete. The writer also acquires the cross-process feedback-ID stripes on this
same transaction (ADR 0025). Reusing the connection avoids exhausting a
single-connection pool while keeping first-write identity stable across
native, LangSmith, multipart and annotation writers.

Optional copying and the review state must commit in one Postgres transaction.
Prepare source IO/attachments and validate every answer before feedback writes;
write the example revision on the held connection, then archive/write feedback
and mark the item before committing. On validation failure, no feedback,
example or review state is committed; prepared unreferenced blobs are discarded
best effort (the orphan sweep handles crashes). A failure after an external
archive/ClickHouse write can leave deterministic feedback while the metadata
transaction rolls back; retrying a still-pending item converges on those IDs.
An ambiguous commit is resolved by reading the item: a committed item rejects
resubmission with 409 and already has its example. Never delete uploaded blobs
on an ambiguous commit, because a committed revision may reference them.

The example UUIDv5 includes queue, item and destination dataset. A caller opts
in with `add_to_dataset_id`, or `add_to_dataset: true` to use the queue default.
A default alone never creates an example. An explicit destination wins; opting
in without either destination is 400. Only completed run items can be copied.
The queue and item are locked before the destination dataset, then feedback
configs and feedback-ID stripes; all metadata work reuses one connection.

This D8 amendment replaces post-commit copying and correction by resubmission:
rejecting repeats while retaining that older copy protocol would strand failed
copies without a recovery path. Previously accepted reviews remain terminal.

**Bounds.** Queue settings and rubric encode to at most 64 KiB of JSON,
with at most 100 rubric keys. Names and reviewers are 1–256 UTF-8 bytes;
thread ids are 1–1,024 bytes; Postgres text fields cannot contain NUL.
Reservation lifetime is configurable from 1 to 86,400 seconds.

**Adding items.** The native request accepts exactly one of `items`,
`run_ids` or `run_filter` (a `RunQuery`). `max_items` caps filter matches
at 1,000 by default; internal pages have at most 200 rows. By target (runs by id, threads by project and thread
id) or from a run query (the runs of a filter and time range, at most
1,000 per request). Run items take their identity (project, trace,
start time) from the trace store: a run that is not stored is 404 and
nothing is added. Supplied lookup hints must agree with the stored run. Adding a target that is in the queue already is a
no-op. Thread items name a live project of the workspace; their turns
are read when they are reviewed.

**LangSmith compatibility.** The SDKs' methods will be served under
`/langsmith` with LangSmith's shapes: queues as
`AnnotationQueueWithDetails` (`tenant_id` the workspace, `queue_type`
`single`, the rubric, `reservation_minutes`), queue runs as runs with
`queue_run_id` (the item), `added_at` and `last_reviewed_time`, in queue
order; `GET .../run/{index}` reads the queue's items in that order;
`DELETE .../runs/{id}` takes the item's id or the run's (an item-id match wins, and at most one item is removed); `GET .../size`
counts pending items; the list status `needs_my_review` is pending,
`completed` is completed or skipped, `needs_others_review` is pending
items another reviewer holds. `/feedback-configs` maps onto orrery's one
config per key: creating an identical config returns it, a different one
is 400; every config is enforced (`is_enforced: true`), since orrery
checks feedback against it. Config creation and partial updates are atomic;
omitted score direction preserves an existing key's direction. Feedback
accepts both `feedback_config` and JS `feedbackConfig`, provided their
parsed configs agree if both are supplied.

**Deleting.** Deleting a queue deletes its rubric and items (submitted
feedback stays), so the feedback configs its rubric used can be deleted
again; deleting a config that a live queue's rubric uses stays 409.

## Consequences

- One review per item, as the schema has it: several reviews per item
  (inter-annotator agreement) need a per-reviewer submissions table.
- A reviewer name is not authenticated: with API keys every caller of
  the workspace can review under any name. Accounts fix that.
- Thread items are not checked against the trace store when added (a
  thread id is only a value of its runs' metadata); a thread with no
  turns reads as empty.
- Expired reservations are not swept: the next request for an item takes
  them over, so nothing needs a background loop.

## Alternatives considered

- **Lease items through the job queue.** Reviewers are people, not
  workers: a queue row per item already exists and reservations use short
  Postgres transactions.
- **Soft-deleted queues.** Their rubric rows would keep pinning feedback
  configs, and nothing reads a deleted queue.
- **Random feedback ids per submission.** A corrected review would add
  entries instead of replacing them, and a retried submission would
  duplicate them.
