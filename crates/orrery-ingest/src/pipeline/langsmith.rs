//! The LangSmith endpoints of [`Ingest`] (`docs/contracts/langsmith-compat.md`
//! sections 4.4 to 4.6): multipart and batch ingest, and the
//! single-operation create and update.

use bytes::Bytes;
use futures_util::Stream;
use orrery_blob::ArchiveProtocol;
use orrery_core::ids::RunId;

use super::decode::{decode_batch, decode_multipart, decode_single};
use super::{
    InFlight, Ingest, IngestOutcome, Inner, PARTS_PER_OPERATION, RequestInfo, blocking, observed,
};
use crate::body;
use crate::error::IngestError;
use crate::json;
use crate::langsmith::multipart::{AttachmentSink, PartLimits, read_multipart};
use crate::langsmith::op::OpKind;
use crate::shape::{JSON_VALUE_BYTES, Shape, json_array_elements, json_shape};

/// The shape of a decoded `/runs/batch` body: its operations and values.
fn batch_shape(body: &[u8]) -> Shape {
    let text = json::repair(body);
    Shape {
        operations: json_array_elements(&text, &[&["post", "patch"]]),
        ..json_shape(text.as_bytes())
    }
}

/// The shape of a decoded single-operation body.
fn single_shape(body: &[u8]) -> Shape {
    Shape {
        operations: 1,
        ..json_shape(body)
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
        let boundary = boundary_of(info.content_type)?;
        let request = self
            .inner
            .receive(info, body, ArchiveProtocol::LangsmithMultipart)
            .await?;
        self.inner.process_multipart(request, &boundary).await
    }

    async fn batch_unobserved<S, E>(
        &self,
        info: RequestInfo<'_>,
        body: S,
    ) -> Result<IngestOutcome, IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        let request = self
            .inner
            .receive(info, body, ArchiveProtocol::LangsmithBatch)
            .await?;
        self.inner.process_batch(request).await
    }

    async fn create_run_unobserved<S, E>(
        &self,
        info: RequestInfo<'_>,
        body: S,
    ) -> Result<(), IngestError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
    {
        let request = self
            .inner
            .receive(info, body, ArchiveProtocol::LangsmithRun)
            .await?;
        self.inner.process_create(request).await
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
        let request = self
            .inner
            .receive(info, body, ArchiveProtocol::LangsmithPatch)
            .await?;
        self.inner.process_update(request, run_id).await
    }
}

/// The boundary of a multipart request's content type.
pub(super) fn boundary_of(content_type: Option<&str>) -> Result<String, IngestError> {
    content_type
        .and_then(|content_type| multer::parse_boundary(content_type).ok())
        .ok_or(IngestError::Invalid(
            "the body must be multipart/form-data with a boundary",
        ))
}

impl Inner {
    /// Decodes and ingests a multipart request whose body was read.
    pub(super) async fn process_multipart(
        &self,
        mut request: InFlight,
        boundary: &str,
    ) -> Result<IngestOutcome, IngestError> {
        let limits = self.config.body;
        let held = request.raw.len();
        let stream = body::decode_stream(request.raw.clone(), request.encoding, limits);
        let sink = AttachmentSink {
            blob: &self.stores.blob,
            scope: request.scope,
            request_id: request.request_id,
            limit: u64::try_from(limits.max_decoded_bytes).unwrap_or(u64::MAX),
            // A job key writes no attachment: refused before one is stored.
            forbidden: request.job_trace.is_some(),
        };
        let max_operations = self.config.max_operations;
        let counts = PartLimits {
            max_operations,
            max_parts: max_operations.saturating_mul(PARTS_PER_OPERATION),
            max_decoded: limits.max_decoded_bytes,
        };
        let parts = read_multipart(
            stream,
            boundary,
            &sink,
            counts,
            &mut request.reservation,
            held,
        )
        .await?;
        let rules = request.mapping_rules;
        let decoded = blocking(move || {
            crate::json::with_mapping_rules(rules, || Ok(decode_multipart(parts)))
        })
        .await?;
        self.ingest(request, decoded).await
    }

    /// Decodes and ingests a batch request whose body was read.
    pub(super) async fn process_batch(
        &self,
        mut request: InFlight,
    ) -> Result<IngestOutcome, IngestError> {
        let body = self.decoded_body(&mut request).await?;
        let shape = {
            let body = body.clone();
            blocking(move || Ok(batch_shape(&body))).await?
        };
        self.admit(&mut request, shape, JSON_VALUE_BYTES).await?;
        let rules = request.mapping_rules;
        let decoded =
            blocking(move || crate::json::with_mapping_rules(rules, || decode_batch(&body)))
                .await?;
        self.ingest(request, decoded).await
    }

    /// Decodes and ingests a single create whose body was read.
    pub(super) async fn process_create(&self, mut request: InFlight) -> Result<(), IngestError> {
        let body = self.decoded_body(&mut request).await?;
        self.admit(&mut request, single_shape(&body), JSON_VALUE_BYTES)
            .await?;
        let rules = request.mapping_rules;
        let candidate = blocking(move || {
            crate::json::with_mapping_rules(rules, || decode_single(&body, OpKind::Post, None))
        })
        .await?;
        // Before the duplicate check, so a job key learns nothing about
        // runs outside its trace.
        if let Some(grant) = &request.job_trace {
            super::check_job_trace(grant, &candidate)?;
        }
        self.check_not_created(&request, candidate.head.id).await?;
        self.ingest_single(request, candidate).await
    }

    /// Decodes and ingests a single update whose body was read.
    pub(super) async fn process_update(
        &self,
        mut request: InFlight,
        run_id: RunId,
    ) -> Result<(), IngestError> {
        let body = self.decoded_body(&mut request).await?;
        self.admit(&mut request, single_shape(&body), JSON_VALUE_BYTES)
            .await?;
        let rules = request.mapping_rules;
        let candidate = blocking(move || {
            crate::json::with_mapping_rules(rules, || {
                decode_single(&body, OpKind::Patch, Some(run_id))
            })
        })
        .await?;
        self.ingest_single(request, candidate).await
    }
}

impl Ingest {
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
}
