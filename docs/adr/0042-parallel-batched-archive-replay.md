# 0042. Parallel, batched archive replay

- **Status:** Accepted
- **Date:** 2026-11-14

## Context

The raw event archive is orrery's disaster-recovery copy: `orrery replay`
rebuilds the trace store from it ([architecture 6.6](../architecture.md#66-raw-event-archive-and-replay)).
The compat lane's restore drill B-03 replayed 100,000 single creates at 24.0
records a second (4,164.8 s, `compat-2026-11/final2/B-03-20261112T013627Z`):
a million events would take half a day, which is not a recovery.

Each record was replayed alone and waited for everything it did. A create
first looked its run up in ClickHouse, to answer a second create as a
duplicate, then waited for its own insert: one read and one insert, about
40 ms, per record. Workspaces were replayed one after another.

What a replay must keep: every record is placed in archive order, so a create
is known before the updates after it and a second create is still a
duplicate; every read of the trace store sees every record before it; the
replayed rows are byte for byte what a replay one record at a time writes,
so digests equal the live store's.

## Decision

1. **A record's writes are not waited for.** A replayed record without
   feedback hands its events to the trace store's group commit, not urgent,
   and the replay places the next one. Pending identities stay beside their
   writes, apart from the durable identity cache. A successful write publishes
   its identities in archive order; a failed write publishes none, so a later
   archived retry can restore it. Writes are batched by the group commit
   (an insert per 250 ms or per 100,000 rows, not one per record).
   Each pending write keeps its decoded-memory reservation until the write
   completes, including any wait for admission to the storage writer's budget.
   The shared ingest budget backpressures further decoding across workspaces;
   the archive-byte window below is not a bound on expanded payload memory.
   A record the full budget refuses while it is decoded is not a failed record:
   the replay settles its own writes in flight, which hands their share back,
   and tries the record again, for up to two minutes. A live request refused the
   same way is sent again by its client; nobody sends an archived record again.
2. **Reads wait for the writes in flight.** Before any read of the trace
   store (an identity lookup, a deferred update's resolution, feedback), before
   using an identity affected by pending writes (including duplicate detection),
   and before a record with feedback, the replay waits for every write in flight,
   and when 8,192 records, 32,768 events or 64 MiB are in flight. So a read
   sees every earlier record, as before. A write that fails is counted in the
   report's `failed` by kind and leaves `written`. Deferred-update resolution
   settles affected identities before inspecting its cache; removing cache hits
   from a later storage lookup must not bypass that barrier.
3. **Into an empty database, nothing written is looked up.** `orrery replay`
   checks that the target holds none of a workspace's events (it already
   refuses one that does, without `--allow-existing`). Then the replay knows
   every stored run, since it wrote them, and a run it never wrote is not
   looked up: a first create costs no read.
4. **Workspaces replay in parallel.** `orrery replay --parallel <n>` (default 4)
   replays that many distinct workspaces at once, each in archive order;
   selectors are deduplicated before target emptiness checks and dispatch, so
   each workspace has one replay state and one complete report. Workspaces
   share no order. The next archive segment is read while one is replayed.
5. `Ingest::replay_record`, replaying one record alone, keeps waiting for its
   writes.

## Consequences

- B-03 at 20,000 events replays at 1,053.8 records a second with read-backs
  equal (`store-2026-11/drills/B-03-20261114T100150Z`), against 24.0 before;
  the larger runs are in the store lane's evidence.
- A replay holds the ids of the runs it wrote, about 50 bytes a run: 500 MB at
  ten million runs.
- A crash mid-replay may lose the writes in flight, as it lost the record being
  replayed before; replay is rerun into a fresh database either way.
- An in-place replay (`--allow-existing`) still looks runs up, since the
  database holds them; it gains the batched inserts only.

## Alternatives considered

- **Replay records concurrently within a workspace.** Breaks the order a create
  and its updates need, and a duplicate create could be stored twice.
- **Merge a window's records into one write.** One bad record would fail the
  window; the group commit already retries each write of a failed group alone.
- **Read every identity of a window in one query.** Needs the pipeline's
  placement split from its reads; the empty-target rule removes those reads
  for a recovery, which is the case that matters.
- **Urgent writes in flight.** Small inserts, many parts: the group commit's
  interval batches better for the same wait.
