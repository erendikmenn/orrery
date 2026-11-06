# Remaining-domain campaign verification

This record covers `campaign/oracle-2` in
`/Users/mehmeterendikmen/Projects/orrery-wt/oracle-2`. It supersedes neither the
historical tracing campaign in `live/VERIFICATION.md` nor the coordinator's full
X3 acceptance gate. Product implementation and other test bodies were not read.
Only oracle files and the explicitly authorized registry records were changed.

## Results

The six machines run independent contract models against HTTP observations.
Feedback compares both native and LangSmith writes, configs, statistics and
filters; datasets track snapshots, versions, tags, as-of reads, splits and
attachments; queues use a scripted worker; rules predict exact sampled job IDs
and deterministic feedback IDs; tenancy uses several authenticated workspaces
with repeated IDs; annotation queues model reservations, submission and progress.
Accepted spec-gap decisions are the defaults in [GAPS.md](../GAPS.md).

| Machine | Sequences | Passed | Known F-007 | Unexpected failures |
| --- | ---: | ---: | ---: | ---: |
| Feedback | 5,000 | 1,718 | 3,282 | 0 |
| Dataset | 5,000 | 5,000 | 0 | 0 |
| Queue | 5,000 | 5,000 | 0 | 0 |
| Rule | 5,000 | 5,000 | 0 | 0 |
| Tenancy | 5,000 | 5,000 | 0 | 0 |
| Annotation | 2,000 | 2,000 | 0 | 0 |

“Known F-007” means every remaining comparison passed and at least one immutable
feedback `created_at` comparison reported F-007. It is neither a clean pass nor an
unexpected failure. Every known divergence in the counted runs has a retained trace report and
operation ledger. Failure groups, corrections, minimized reproductions
and honest minimization limits are in [findings.md](findings.md).

[domain-evidence.json](domain-evidence.json) records counts, action coverage,
completed seed intervals, commit and executable hashes, worker counts and summary
hashes. No repeated seed is counted twice within a machine. Every counted sequence
had a 12-action generated plan. Early runs were stopped at hashed checkpoints to
improve the runner; only completed records in their immutable summaries count.
Their clean-tree interruption attestations are included. Later runs completed
normally with clean-tree start and end checks. Infrastructure failures and model
pilot failures are excluded and separately retained in
[excluded-trials.json](excluded-trials.json); they are not hidden as passes.

The volume lane used the dedicated `orrery-w3` stack, HTTP 43484, gRPC 43317,
ClickHouse HTTP/native 43123/43900, Postgres 43532 and S3 43333. The tested server
used the local file blob store. Queue and Rule used up to 16 concurrent workers;
Feedback, Dataset and Tenancy used 12, and AnnotationQueue used 8. Queue and Rule
were not run concurrently in different runner processes because their global
worker lease endpoint can lease each other's work. No LLM/provider calls were
needed. The excluded pilots are not evidence that higher
concurrency is safe; the final Rule run was monitored independently.

## Internal observations and named cases

The 36 serial samples (six per machine) had no unexpected failures. F-007 remains
explicitly known. Read-only SQL checks cover raw feedback versions/tombstones,
configs, dataset histories and counts, job state/attempts, deterministic rule jobs,
tenant canaries and annotation item states. Feedback archives are correlated with
accepted native/compatibility writes, including rule and annotation feedback;
archive envelopes, acknowledgement ordering and counts are checked. Counters
check archive records and leased jobs. The probe schema fingerprint is pinned.

These samples performed 48 workspace allow-existing replays, preserving selected
feedback storage fields and archive hashes. This is a bounded replay check, not
fresh-database reconstruction, every-column trace replay or the X3 500-workspace
gate. Exact per-sample provenance, counts and coverage are retained in
[supplemental-evidence.json](supplemental-evidence.json).

Named checks passed for concurrent same-reviewer reservations, distinct reviewers,
real reservation expiry and stale submission rejection, repeated submission's
single dataset copy, real worker lease expiry, revoked old credentials and stale
completion fencing, two-workspace lease fairness and concurrent lease uniqueness,
concurrent dataset commits, invalid attachment-retain atomicity, retry exhaustion
and explicit retry attempts, and disabled/re-enabled rule history with explicit
idempotent backfill. These are finite samples, not exhaustive race proofs.

## Reproduction and checks

All shell commands in this record run after:

```sh
cd /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2
```

The exact campaign commands and check results are in [commands.md](commands.md).
`domain-evidence.json` binds their counted results to the clean revisions.
The ignored `.campaign/<artifact>` directories retain full summaries and
`<seed>/{plan.json,oplog.jsonl,trace-report.json,trace-report.html}` for divergences.
They are local review artifacts, not a portable committed archive of every run.
The committed F-007 plan is portable; its final one-sequence rerun at `04bad34`
reported one known divergence, 20 requests, 37 checks and no unexpected failure.

The owned server was stopped, and the dedicated compose containers, network and
volumes were removed. A post-cleanup process/container check found none remaining.
Local file archives and sanitized review artifacts remain in ignored `.campaign`.

See [findings.md](findings.md) for remaining live coverage, the unclassified
availability incident and the intermediate test-failure history exception.
