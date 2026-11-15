# 0038. Migrate, then roll; page cursors are versioned and never portable to an older API

- **Status:** Accepted
- **Date:** 2026-11-13

## Context

orrery runs as several processes of one binary (`api`, `ingest`, `worker`;
[architecture section 3](../architecture.md)). Upgrading a deployment replaces
them one at a time, so for a while processes of two versions, N-1 and N, share
the stores. The robustness plan named this D15 and left it open; the compat
lane's drills measured it on real binaries:

- **U-05** ran schema N with N-1 ingest beside N api and worker processes, and
  the reverse, for the whole window: every write was acknowledged and
  readable through both versions and both versions read the same answers. One
  check failed: a page cursor N handed out was refused by an N-1 api with 400,
  because N's runs cursors (`runs2`, order by the bytes of the run id, bb26d75a)
  are a kind N-1 does not know.
- **U-06** started N-1 against schema N: `migrate` and the default start refuse
  a database whose migrations they do not know.

A cursor names a place in one order (data model 6). Translating a newer
cursor for an older server would mean the older server resuming in an order
it does not implement, which skips or repeats rows; there is no faithful
translation.

## Decision

1. **Migrate, then roll.** An upgrade runs N's `orrery migrate` first, then
   replaces processes. During the roll, N-1 `ingest` and `worker` processes
   may keep running against schema N: every migration from now on must keep
   the previous release's processes working on the new schema (additive DDL,
   no column N-1 writes becomes required, no meaning of a column N-1 reads
   changes). U-05 holds a release to this with real N-1 binaries.
2. **No downgrade.** An N-1 binary refuses to start against a newer schema
   (U-06); rolling back means restoring the stores, not starting old
   binaries.
3. **Page cursors are versioned.** Every cursor begins with a kind, letters
   naming its list and digits its version (`runs2`, `turns2`, `threads1`,
   `traces1`, `fb1`, `cmp1`; inside the base64url of metadata cursors, `m1`
   and `d1`). A change of what a position means takes a new version. A server
   keeps reading the versions it has read (N continues an N-1 walk), and
   refuses a cursor of the same list with a **higher** version with 400 and
   the stable code `cursor_version_unsupported` (`details.field` is
   `cursor`; LangSmith's surface: 400 with a `detail`). A client that gets it
   restarts from the first page. Anything else that does not parse stays 400
   `invalid_request`.
4. **Runbook.** Roll the `api` processes together (or drain them behind the
   load balancer) so one client's walk is not served by both versions; a
   client that still meets the code restarts its walk. orrery's own stored
   cursors (a rule backfill's position) meet the same refusal: an N-1 worker
   that leads the rule scheduler during the roll does not advance a backfill
   an N worker moved to a newer cursor version, so roll the `worker`
   processes promptly after `migrate`.
5. **Release tags.** Only local annotated milestone tags, as already allowed;
   no other tags are introduced for upgrades.

The first release to carry this refusal is the one this ADR lands in. A
release older than it cannot name the code: it answers 400 `invalid_request`
for a cursor it does not know, which a client treats the same way.

## Consequences

- A rolling upgrade loses no write and keeps reads equal across versions;
  what it can lose is a client's position in a walk, which is restarted, never
  silently skipped or repeated.
- Every migration is reviewed for N-1 compatibility, and U-05 must pass for
  the previous release before a release.
- A cursor format change costs a version bump and a reader for the old
  version until no stored cursor of it can remain.

## Alternatives considered

- **Translate newer cursors in older servers.** Impossible without the newer
  order's implementation; a best effort skips or repeats rows.
- **Freeze the cursor formats.** Blocks fixes like bb26d75a, which changed what
  a position means.
- **Stop every process for an upgrade.** Gives up availability the U-05
  results show is safe to keep.
