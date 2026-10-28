//! The LangSmith endpoints of [`Ingest`] (`docs/contracts/langsmith-compat.md`
//! sections 4.4 to 4.6): multipart and batch ingest, and the
//! single-operation create and update.

use bytes::Bytes;
use futures_util::Stream;
use orrery_blob::ArchiveProtocol;
use orrery_core::ids::RunId;

use super::decode::{decode_batch, decode_multipart, decode_single};
use super::{Ingest, IngestOutcome, RequestInfo, blocking};
use crate::body;
use crate::error::IngestError;
use crate::langsmith::multipart::{AttachmentSink, read_multipart};
use crate::langsmith::op::OpKind;

impl Ingest {
    /// `POST /runs/multipart`.
    pub async fn multipart<S, E>(
        &self,
        info: RequestInfo<'_>,
        body: S,
    ) -> Result<IngestOutcome, IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        let boundary = info
            .content_type
            .and_then(|content_type| multer::parse_boundary(content_type).ok())
            .ok_or(IngestError::Invalid(
                "the body must be multipart/form-data with a boundary",
            ))?;
        let mut request = self
            .inner
            .receive(info, body, ArchiveProtocol::LangsmithMultipart)
            .await?;
        let limits = self.inner.config.body;
        let held = request.raw.len();
        let stream = body::decode_stream(request.raw.clone(), request.encoding, limits);
        let sink = AttachmentSink {
            blob: &self.inner.stores.blob,
            scope: request.scope,
            request_id: request.request_id,
            limit: u64::try_from(limits.max_decoded_bytes).unwrap_or(u64::MAX),
        };
        let parts =
            read_multipart(stream, &boundary, &sink, &mut request.reservation, held).await?;
        let decoded = blocking(move || Ok(decode_multipart(parts))).await?;
        self.inner.ingest(request, decoded).await
    }

    /// `POST /runs/batch`.
    pub async fn batch<S, E>(
        &self,
        info: RequestInfo<'_>,
        body: S,
    ) -> Result<IngestOutcome, IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        let mut request = self
            .inner
            .receive(info, body, ArchiveProtocol::LangsmithBatch)
            .await?;
        let body = self.inner.decoded_body(&mut request).await?;
        let decoded = blocking(move || decode_batch(&body)).await?;
        self.inner.ingest(request, decoded).await
    }

    /// `POST /runs`: one create. Fails with [`IngestError::Conflict`] when
    /// the run was created before.
    pub async fn create_run<S, E>(&self, info: RequestInfo<'_>, body: S) -> Result<(), IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        let mut request = self
            .inner
            .receive(info, body, ArchiveProtocol::LangsmithRun)
            .await?;
        let body = self.inner.decoded_body(&mut request).await?;
        let candidate = blocking(move || decode_single(&body, OpKind::Post, None)).await?;
        self.inner
            .check_not_created(&request.scope, candidate.head.id)
            .await?;
        self.inner.ingest_single(request, candidate).await
    }

    /// `PATCH /runs/{run_id}`: one update. Fails with
    /// [`IngestError::RunNotFound`] when it has no `dotted_order` and the
    /// run is not stored.
    pub async fn update_run<S, E>(
        &self,
        info: RequestInfo<'_>,
        run_id: RunId,
        body: S,
    ) -> Result<(), IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        let mut request = self
            .inner
            .receive(info, body, ArchiveProtocol::LangsmithPatch)
            .await?;
        let body = self.inner.decoded_body(&mut request).await?;
        let candidate = blocking(move || decode_single(&body, OpKind::Patch, Some(run_id))).await?;
        self.inner.ingest_single(request, candidate).await
    }
}
