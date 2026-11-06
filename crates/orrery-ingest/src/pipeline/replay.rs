//! Replaying the raw event archive (`docs/architecture.md` section 6.6,
//! `docs/contracts/data-model.md` section 8.4).
//!
//! An archived request goes through the same decoding, placement, pricing,
//! offload and writes as when it was received, with the request id,
//! receive time and `seq` block its envelope recorded, so its events get
//! the same event ids, `seq` and receive times (and costs: prices are
//! taken as of the receive time). It is not archived again. Records are
//! replayed one at a time in archive order (by receive hour, node and
//! segment), so a create is stored before the updates that follow it.

use std::collections::BTreeMap;
use std::sync::Arc;

use orrery_blob::{ArchiveEnvelope, ArchiveProtocol, ArchiveRecord};
use orrery_core::ids::{RunId, WorkspaceId, WorkspaceScope};
use orrery_core::seq::SeqBlock;

use tracing::Instrument as _;

use super::langsmith::boundary_of;
use super::{InFlight, Ingest, MAPPING_RULES};
use crate::body::ContentEncoding;
use crate::error::IngestError;
use crate::feedback::StartWindow;
use crate::feedback::writer::{FeedbackError, FeedbackReplay, FeedbackWriter};
use crate::otlp::{self, OtlpFormat};

/// What replaying one record did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replayed {
    /// Its events (and feedback) were written.
    Written,
    /// A create of a run that was already created (answered 409 when it
    /// was received): nothing was written, as then.
    Duplicate,
    /// Not replayed, for this reason.
    Skipped(&'static str),
}

/// What replaying a workspace's archive did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayReport {
    /// Segments read.
    pub segments: usize,
    /// Records read.
    pub records: usize,
    /// Records whose events were written.
    pub written: usize,
    /// Creates of runs already created.
    pub duplicates: usize,
    /// Records not replayed, by reason.
    pub skipped: BTreeMap<&'static str, usize>,
    /// Records that failed, by error kind.
    pub failed: BTreeMap<&'static str, usize>,
}

/// A single operation whose project is gone, like a feedback change's.
const PROJECT_DELETED: Replayed = Replayed::Skipped("project deleted since");

/// The run id of a `PATCH /runs/{run_id}` path.
fn patched_run(path: &str) -> Option<RunId> {
    path.rsplit('/').next()?.parse().ok()
}

impl Ingest {
    /// Replays one archived request into the trace store.
    pub async fn replay_record(&self, record: ArchiveRecord) -> Result<Replayed, IngestError> {
        let envelope = record.envelope;
        let protocol = envelope.protocol;
        let expected_rules = match protocol {
            ArchiveProtocol::OtlpHttpProtobuf
            | ArchiveProtocol::OtlpHttpJson
            | ArchiveProtocol::OtlpGrpc => otlp::MAPPING_RULES,
            _ => MAPPING_RULES,
        };
        if !(1..=expected_rules).contains(&envelope.mapping_rules) {
            return Ok(Replayed::Skipped("recorded under other mapping rules"));
        }
        let inner = &self.inner;
        let mut reservation = inner.budget.reservation();
        reservation.ensure(record.body.len()).await?;
        let span = tracing::info_span!(
            "replay_request",
            ingest_request_id = %envelope.request_id,
            workspace = %envelope.workspace_id,
            protocol = ?protocol,
        );
        let request = InFlight {
            span,
            scope: WorkspaceScope::new(envelope.workspace_id),
            // An archived request was checked when it was received.
            job_trace: None,
            request_id: envelope.request_id,
            received_at: envelope.received_at,
            protocol,
            encoding: ContentEncoding::from_header(envelope.content_encoding.as_deref())?,
            path: envelope.path,
            content_type: envelope.content_type,
            content_encoding: envelope.content_encoding,
            raw: record.body,
            reservation,
            // Replay waits for each record's writes: no group to wait for.
            urgent: true,
            mapping_rules: envelope.mapping_rules,
            project_hint: envelope.project_hint,
            pinned_seq: Some(SeqBlock {
                base: envelope.seq_base,
                count: envelope.seq_count,
            }),
            replay: true,
            rejected_feedback: envelope.rejected_feedback,
            feedback_materialized: envelope.feedback_materialized,
        };
        match protocol {
            ArchiveProtocol::LangsmithMultipart => {
                let boundary = boundary_of(request.content_type.as_deref())?;
                inner.process_multipart(request, &boundary).await?;
            }
            ArchiveProtocol::LangsmithBatch => {
                inner.process_batch(request).await?;
            }
            ArchiveProtocol::LangsmithRun => match inner.process_create(request).await {
                Err(IngestError::Conflict) => return Ok(Replayed::Duplicate),
                Err(IngestError::UnknownProject) => return Ok(PROJECT_DELETED),
                result => result?,
            },
            ArchiveProtocol::LangsmithPatch => {
                let run_id = patched_run(&request.path)
                    .ok_or(IngestError::Invalid("the archived path names no run"))?;
                match inner.process_update(request, run_id).await {
                    Err(IngestError::UnknownProject) => return Ok(PROJECT_DELETED),
                    result => result?,
                }
            }
            ArchiveProtocol::OtlpHttpProtobuf | ArchiveProtocol::OtlpGrpc => {
                inner.ingest_otlp(request, OtlpFormat::Protobuf).await?;
            }
            ArchiveProtocol::OtlpHttpJson => {
                inner.ingest_otlp(request, OtlpFormat::Json).await?;
            }
            ArchiveProtocol::LangsmithFeedback
            | ArchiveProtocol::LangsmithFeedbackUpdate
            | ArchiveProtocol::LangsmithFeedbackDelete
            | ArchiveProtocol::OrreryFeedback => return self.replay_feedback(&request).await,
            ArchiveProtocol::OrreryDelete => {
                return Ok(Replayed::Skipped("protocol not replayed yet"));
            }
        }
        Ok(Replayed::Written)
    }

    /// Replays an archived feedback change ([`FeedbackWriter`]).
    async fn replay_feedback(&self, request: &InFlight) -> Result<Replayed, IngestError> {
        let inner = &self.inner;
        let envelope = ArchiveEnvelope {
            request_id: request.request_id,
            received_at: request.received_at,
            workspace_id: request.scope.workspace_id(),
            protocol: request.protocol,
            path: request.path.clone(),
            content_type: request.content_type.clone(),
            content_encoding: request.content_encoding.clone(),
            project_hint: None,
            seq_base: request.pinned_seq.map_or(0, |seq| seq.base),
            seq_count: request.pinned_seq.map_or(0, |seq| seq.count),
            mapping_rules: request.mapping_rules,
            rejected_feedback: Vec::new(),
            feedback_materialized: request.feedback_materialized,
        };
        let writer = FeedbackWriter::new(
            Arc::clone(&inner.stores.storage),
            inner.stores.meta.clone(),
            Arc::clone(&inner.stores.archive),
            StartWindow {
                max_age: inner.config.max_start_age,
                max_ahead: inner.config.max_start_ahead,
            },
        );
        let replayed = writer
            .replay(&envelope, &request.raw)
            .instrument(request.span.clone())
            .await
            .map_err(|err| match err {
                FeedbackError::Ingest(err) => err,
                _ => IngestError::Invalid("an archived feedback change is invalid"),
            })?;
        Ok(match replayed {
            FeedbackReplay::Written => Replayed::Written,
            FeedbackReplay::Skipped(reason) => Replayed::Skipped(reason),
        })
    }

    /// Replays every archive segment of `workspace`, in key order, then
    /// resolves the updates still waiting for their run's project. A record
    /// that fails is counted and the replay goes on; a segment that cannot
    /// be read fails the replay.
    pub async fn replay_workspace(
        &self,
        workspace: WorkspaceId,
    ) -> Result<ReplayReport, IngestError> {
        let blob = &self.inner.stores.blob;
        let mut report = ReplayReport::default();
        for key in blob.list_archive_segments(workspace).await? {
            let records = blob.read_archive_segment(&key).await?;
            report.segments += 1;
            for record in records {
                report.records += 1;
                match self.replay_record(record).await {
                    Ok(Replayed::Written) => report.written += 1,
                    Ok(Replayed::Duplicate) => report.duplicates += 1,
                    Ok(Replayed::Skipped(reason)) => {
                        *report.skipped.entry(reason).or_default() += 1;
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, segment = %key, "an archived request could not be replayed");
                        *report.failed.entry(err.kind()).or_default() += 1;
                    }
                }
            }
        }
        tracing::info!(
            %workspace,
            segments = report.segments,
            records = report.records,
            written = report.written,
            "archive replayed"
        );
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_paths_name_their_run() {
        let run = RunId::new_v7();
        assert_eq!(patched_run(&format!("/langsmith/runs/{run}")), Some(run));
        assert_eq!(patched_run("/langsmith/runs/not-a-run"), None);
        assert_eq!(patched_run(""), None);
    }
}
