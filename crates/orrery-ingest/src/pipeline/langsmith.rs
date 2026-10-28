//! The LangSmith endpoints of [`Ingest`] (`docs/contracts/langsmith-compat.md`
//! sections 4.4 to 4.6): multipart and batch ingest, and the
//! single-operation create and update.

use bytes::Bytes;
use futures_util::Stream;
use orrery_blob::ArchiveProtocol;
use orrery_core::ids::RunId;

use super::decode::{decode_batch, decode_multipart, decode_single};
use super::{Ingest, IngestOutcome, PARTS_PER_OPERATION, RequestInfo, blocking, observed};
use crate::body;
use crate::error::IngestError;
use crate::json;
use crate::langsmith::multipart::{AttachmentSink, PartLimits, read_multipart};
use crate::langsmith::op::OpKind;
use crate::shape::{JSON_VALUE_BYTES, Shape, json_array_elements, json_values};

/// The shape of a decoded `/runs/batch` body: its operations and values.
fn batch_shape(body: &[u8]) -> Shape {
    let text = json::repair(body);
    Shape {
        operations: json_array_elements(&text, &[&["post", "patch"]]),
        values: json_values(text.as_bytes()),
    }
}

/// The shape of a decoded single-operation body.
fn single_shape(body: &[u8]) -> Shape {
    Shape {
        operations: 1,
        values: json_values(body),
    }
}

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
        observed(
            ArchiveProtocol::LangsmithMultipart,
            self.multipart_unobserved(info, body).await,
        )
    }

    async fn multipart_unobserved<S, E>(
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
        let max_operations = self.inner.config.max_operations;
        let counts = PartLimits {
            max_operations,
            max_parts: max_operations.saturating_mul(PARTS_PER_OPERATION),
        };
        let parts = read_multipart(
            stream,
            &boundary,
            &sink,
            counts,
            &mut request.reservation,
            held,
        )
        .await?;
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
        observed(
            ArchiveProtocol::LangsmithBatch,
            self.batch_unobserved(info, body).await,
        )
    }

    async fn batch_unobserved<S, E>(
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
        let shape = {
            let body = body.clone();
            blocking(move || Ok(batch_shape(&body))).await?
        };
        self.inner
            .admit(&mut request, shape, JSON_VALUE_BYTES)
            .await?;
        let decoded = blocking(move || decode_batch(&body)).await?;
        self.inner.ingest(request, decoded).await
    }

    /// `POST /runs`: one create. Fails with [`IngestError::Conflict`] when
    /// the run was created before.
    pub async fn create_run<S, E>(&self, info: RequestInfo<'_>, body: S) -> Result<(), IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        observed(
            ArchiveProtocol::LangsmithRun,
            self.create_run_unobserved(info, body).await,
        )
    }

    async fn create_run_unobserved<S, E>(
        &self,
        info: RequestInfo<'_>,
        body: S,
    ) -> Result<(), IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        let mut request = self
            .inner
            .receive(info, body, ArchiveProtocol::LangsmithRun)
            .await?;
        let body = self.inner.decoded_body(&mut request).await?;
        self.inner
            .admit(&mut request, single_shape(&body), JSON_VALUE_BYTES)
            .await?;
        let candidate = blocking(move || decode_single(&body, OpKind::Post, None)).await?;
        self.inner
            .check_not_created(&request, candidate.head.id)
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
        observed(
            ArchiveProtocol::LangsmithPatch,
            self.update_run_unobserved(info, run_id, body).await,
        )
    }

    async fn update_run_unobserved<S, E>(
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
        self.inner
            .admit(&mut request, single_shape(&body), JSON_VALUE_BYTES)
            .await?;
        let candidate = blocking(move || decode_single(&body, OpKind::Patch, Some(run_id))).await?;
        self.inner.ingest_single(request, candidate).await
    }
}
