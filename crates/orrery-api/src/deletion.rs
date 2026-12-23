//! Deleting traces (`docs/contracts/data-model.md` section 4.4, ADR 0034).
//!
//! The synchronous part ([`delete_traces`], shared by
//! `POST /api/v1/traces/delete` and LangSmith's `POST /runs/delete`)
//! records the fence, writes the tombstone and answers. The background
//! part ([`run_due`], on the worker loops) waits a settle delay, reads
//! what the traces occupy and removes it: run events, merged runs,
//! attachments and feedback (ClickHouse mutations, waited for), payload
//! and attachment blobs, annotation queue items, agent replays, and the judge
//! and job traces of what named them. Queued jobs naming them are cancelled. The
//! pass runs again an hour later for rows a ClickHouse retry delayed.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use orrery_blob::{BlobStore, Tombstone, TombstoneKind};
use orrery_core::error::ErrorCode;
use orrery_core::ids::{ProjectId, RunId, TraceId, WorkspaceScope};
use orrery_core::time::Timestamp;
use orrery_meta::{MetaStore, TraceDeletion};
use orrery_queue::JobQueue;
use orrery_storage::{MAX_TRACE_DELETE, Storage, TraceFootprint};

use crate::error::ApiError;
use crate::state::AppState;

/// How long the first removal waits: longer than the 60 s deferred window,
/// the 10 s fence cache and a margin, so nothing in flight can follow.
pub const TRACE_DELETE_SETTLE: Duration = Duration::from_secs(120);

/// What came of a delete.
#[derive(Debug)]
pub struct DeletedTraces {
    /// The recorded deletion.
    pub deletion: TraceDeletion,
}

/// Fences `trace_ids` of `project`, writes the tombstone and records the
/// deletion. Ids with stored runs only in another project are ignored;
/// ids with no stored run are fenced, so a late span cannot create them.
pub async fn delete_traces(
    state: &AppState,
    scope: &WorkspaceScope,
    project: ProjectId,
    trace_ids: Vec<TraceId>,
    requested_by: &str,
) -> Result<DeletedTraces, ApiError> {
    if trace_ids.is_empty() || trace_ids.len() > MAX_TRACE_DELETE {
        return Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "trace_ids must hold 1 to 1000 ids",
        ));
    }
    // A deleted project's traces stay stored until something like this
    // deletes them, so a deleted project is still a valid target.
    if !state
        .meta()
        .projects()
        .exists_or_deleted(scope, project)
        .await?
    {
        return Err(ApiError::not_found("project"));
    }
    let requested: BTreeSet<TraceId> = trace_ids.into_iter().collect();
    let requested: Vec<TraceId> = requested.into_iter().collect();
    let footprints = state.storage().trace_footprints(scope, &requested).await?;
    let elsewhere: BTreeSet<TraceId> = footprints
        .iter()
        .filter(|footprint| !footprint.project_ids.contains(&project))
        .map(|footprint| footprint.trace_id)
        .collect();
    let fenced: Vec<TraceId> = requested
        .into_iter()
        .filter(|trace| !elsewhere.contains(trace))
        .collect();
    let settle = i64::try_from(TRACE_DELETE_SETTLE.as_micros()).unwrap_or(i64::MAX);
    let deletion = state
        .meta()
        .trace_deletions()
        .fence(
            scope,
            Some(project),
            &fenced,
            requested_by,
            Timestamp::now().saturating_add_micros(settle),
        )
        .await?;
    state
        .blob()
        .put_tombstone(
            scope.workspace_id(),
            &Tombstone {
                kind: TombstoneKind::Traces,
                project_id: Some(project),
                trace_ids: fenced.clone(),
                run_ids: Vec::new(),
                feedback_ids: Vec::new(),
                deleted_at: deletion.created_at,
                hours: Vec::new(),
                created_before: None,
            },
        )
        .await
        .map_err(|err| {
            tracing::warn!(error = %err, "writing a trace tombstone failed");
            ApiError::new(ErrorCode::Unavailable, "the blob store is unavailable")
        })?;
    if let Some(ingest) = state.ingest() {
        ingest.fence_traces(scope, &fenced);
    }
    tracing::info!(
        workspace = %scope.workspace_id(),
        deletion = %deletion.id,
        traces = fenced.len(),
        "traces deleted"
    );
    Ok(DeletedTraces { deletion })
}

/// Writes the tombstone of a deleted project, durable before the delete
/// is acknowledged, so that a restored deployment applies it again.
pub(crate) async fn put_project_tombstone(
    state: &AppState,
    scope: &WorkspaceScope,
    project: ProjectId,
) -> Result<(), ApiError> {
    state
        .blob()
        .put_tombstone(
            scope.workspace_id(),
            &Tombstone {
                kind: TombstoneKind::Project,
                project_id: Some(project),
                trace_ids: Vec::new(),
                run_ids: Vec::new(),
                feedback_ids: Vec::new(),
                deleted_at: Timestamp::now(),
                hours: Vec::new(),
                created_before: None,
            },
        )
        .await
        .map_err(|_| ApiError::new(ErrorCode::Unavailable, "the blob store is unavailable"))?;
    Ok(())
}

/// Why a pass failed.
type PassError = Box<dyn std::error::Error + Send + Sync>;

/// Tuning of the deletion loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeletionConfig {
    /// The second pass runs this long after the first.
    pub repeat_after: Duration,
    /// How long a pass's claim lasts before another process retries it.
    pub claim: Duration,
}

impl Default for DeletionConfig {
    fn default() -> Self {
        Self {
            repeat_after: Duration::from_secs(3_600),
            claim: Duration::from_secs(1_800),
        }
    }
}

/// What a pass needs.
#[derive(Clone)]
pub struct DeletionStores {
    /// The trace store.
    pub storage: Arc<dyn Storage>,
    /// The metadata store.
    pub meta: MetaStore,
    /// The blob store.
    pub blob: BlobStore,
    /// The job queue.
    pub queue: JobQueue,
}

/// Runs the deletions whose next pass is due; returns how many ran.
pub async fn run_due(stores: &DeletionStores, config: DeletionConfig) -> usize {
    let mut done = 0;
    loop {
        let due = stores
            .meta
            .trace_deletions()
            .claim_due(Timestamp::now(), config.claim)
            .await;
        let deletion = match due {
            Ok(Some(deletion)) => deletion,
            Ok(None) => return done,
            Err(err) => {
                tracing::warn!(error = %err, "claiming a trace deletion failed");
                return done;
            }
        };
        let id = deletion.id;
        match pass(stores, &deletion).await {
            Ok(()) => {
                // Two passes: a late rewrite of a row the first one removed
                // comes from a ClickHouse retry that is finished within the
                // hour.
                let next = (deletion.passes == 0).then(|| {
                    let micros = i64::try_from(config.repeat_after.as_micros()).unwrap_or(i64::MAX);
                    Timestamp::now().saturating_add_micros(micros)
                });
                if let Err(err) = stores.meta.trace_deletions().finish_pass(id, next).await {
                    tracing::warn!(error = %err, %id, "recording a trace deletion pass failed");
                }
                done += 1;
            }
            Err(err) => {
                tracing::warn!(error = %err, %id, "a trace deletion pass failed");
                let _ = stores
                    .meta
                    .trace_deletions()
                    .fail_pass(id, &err.to_string())
                    .await;
            }
        }
    }
}

/// One pass over one deletion: idempotent, because a crash between its
/// steps repeats it.
async fn pass(stores: &DeletionStores, deletion: &TraceDeletion) -> Result<(), PassError> {
    #[allow(clippy::disallowed_methods)] // The deletion row names its workspace.
    let scope = WorkspaceScope::new(deletion.workspace_id);
    let mut traces: BTreeSet<TraceId> = deletion.trace_ids.iter().copied().collect();
    let requested: Vec<TraceId> = traces.iter().copied().collect();
    let mut footprints = trace_footprints(stores, &scope, &requested).await?;
    let runs: Vec<RunId> = footprints
        .iter()
        .flat_map(|f| f.run_ids.iter().copied())
        .collect();

    // Cascades: judge traces, then the jobs that named these traces and
    // their own traces. A feedback's `source_run_id` is anything a key
    // chose to send, so only a run that is the trace of a real job counts
    // as a judge trace; a client-set source run is left alone.
    let feedback = stores
        .storage
        .feedback_footprint(&scope, &requested, &runs)
        .await?;
    let source_traces: Vec<TraceId> = feedback
        .source_runs
        .iter()
        .map(|run| TraceId::from_uuid(run.as_uuid()))
        .collect();
    let mut extra: BTreeSet<TraceId> = stores
        .queue
        .job_traces_among(&scope, &source_traces)
        .await?
        .into_iter()
        .collect();
    let (cancelled, job_traces) = stores
        .queue
        .cancel_jobs_naming(&scope, &requested, &runs)
        .await?;
    extra.extend(job_traces);
    extra.retain(|trace| !traces.contains(trace));

    if !extra.is_empty() {
        // Fence them too before removing anything, so they stay gone.
        let list: Vec<TraceId> = extra.iter().copied().collect();
        stores
            .meta
            .trace_deletions()
            .fence_only(&scope, deletion.project_id, &list)
            .await?;
        traces.extend(list.iter().copied());
        footprints.extend(trace_footprints(stores, &scope, &list).await?);
    }
    let all_traces: Vec<TraceId> = traces.iter().copied().collect();
    let all_runs: Vec<RunId> = footprints
        .iter()
        .flat_map(|f| f.run_ids.iter().copied())
        .collect();

    // Late feedback may name a run alone, and these rows are about to stop
    // resolving it.
    stores
        .meta
        .trace_deletions()
        .fence_runs(&scope, &all_runs)
        .await?;

    // The hours are what the archive scrub visits; record them while the
    // rows that hold them are still there.
    let hours: BTreeSet<i64> = footprints
        .iter()
        .flat_map(|f| f.received_hours.iter().copied())
        .chain(feedback.hours.iter().copied())
        .collect();
    if deletion.passes == 0 {
        stores
            .blob
            .put_tombstone(
                deletion.workspace_id,
                &Tombstone {
                    kind: TombstoneKind::Traces,
                    project_id: deletion.project_id,
                    trace_ids: all_traces.clone(),
                    run_ids: all_runs.clone(),
                    feedback_ids: feedback.ids.iter().copied().collect(),
                    deleted_at: deletion.created_at,
                    hours: hours.into_iter().collect(),
                    created_before: None,
                },
            )
            .await?;
    }

    for footprint in &footprints {
        delete_blobs(stores, &scope, footprint).await?;
    }
    // A delete at the request cap plus its cascades is more traces than
    // one call takes.
    for chunk in all_traces.chunks(MAX_TRACE_DELETE) {
        stores.storage.delete_traces(&scope, chunk, &[]).await?;
    }
    stores.storage.delete_traces(&scope, &[], &all_runs).await?;
    let (items, replays) = delete_metadata(stores, &scope, &all_traces).await?;
    tracing::info!(
        deletion = %deletion.id,
        traces = all_traces.len(),
        runs = all_runs.len(),
        cancelled_jobs = cancelled,
        annotation_items = items,
        agent_replays = replays,
        pass = deletion.passes + 1,
        "trace deletion pass finished"
    );
    Ok(())
}

/// Removes what the metadata store holds of `traces`; returns how many
/// annotation items and agent replays.
async fn delete_metadata(
    stores: &DeletionStores,
    scope: &WorkspaceScope,
    traces: &[TraceId],
) -> Result<(u64, u64), PassError> {
    let items = stores
        .meta
        .annotation_queues()
        .delete_items_of_traces(scope, traces)
        .await?;
    let replays = stores
        .meta
        .agent_replays()
        .delete_of_traces(scope, traces)
        .await?;
    Ok((items, replays))
}

/// What each of `traces` occupies, whatever their number.
async fn trace_footprints(
    stores: &DeletionStores,
    scope: &WorkspaceScope,
    traces: &[TraceId],
) -> Result<Vec<TraceFootprint>, PassError> {
    let mut all = Vec::new();
    for chunk in traces.chunks(MAX_TRACE_DELETE) {
        all.extend(stores.storage.trace_footprints(scope, chunk).await?);
    }
    Ok(all)
}

/// Deletes a trace's payload and attachment blobs. A fresh replay writes
/// its own copy of each payload under `replays/{replay}/`, and after a
/// cutover the rows name that copy, so both the live key and every replay
/// copy are deleted, whichever the rows name.
async fn delete_blobs(
    stores: &DeletionStores,
    scope: &WorkspaceScope,
    footprint: &TraceFootprint,
) -> Result<(), PassError> {
    let replays = stores.blob.list_replays().await?;
    for key in &footprint.payload_keys {
        let live = orrery_blob::keys::live_payload_key(key);
        stores.blob.delete_owned(scope, key).await?;
        if live != key {
            stores.blob.delete_owned(scope, live).await?;
        }
        for replay in &replays {
            let copy = format!("{}/{replay}/{live}", orrery_blob::keys::REPLAYS);
            stores.blob.delete_owned(scope, &copy).await?;
        }
    }
    for key in &footprint.attachment_keys {
        stores.blob.delete_owned(scope, key).await?;
    }
    Ok(())
}
