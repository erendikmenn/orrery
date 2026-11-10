//! Finding and deleting orphaned blobs (`docs/contracts/data-model.md`
//! section 8.3).
//!
//! A run attachment is streamed to the blob store before its run event is
//! stored, and an example write uploads its payloads and attachments
//! before it commits. A process that crashes in between leaves blobs that
//! nothing points to. [`BlobStore::stale_blobs`] lists the blobs of those
//! two kinds older than a grace period; the caller checks which of them
//! the trace store or the metadata store still points to, and deletes the
//! rest with [`BlobStore::delete_orphan`]. A deleted run attachment whose
//! request reached the raw archive is written again by a replay, which
//! decodes the archived body, so deleting it never loses data.

use futures_util::stream::BoxStream;
use futures_util::{StreamExt as _, TryStreamExt as _};
use object_store::path::Path;
use orrery_core::ids::{DatasetId, ExampleId, RunId, WorkspaceId};
use orrery_core::time::Timestamp;
use uuid::Uuid;

use crate::error::BlobError;
use crate::keys;
use crate::store::BlobStore;

/// The kinds of blob that crashed writes can orphan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OrphanKind {
    /// `attachments/…`: a LangSmith multipart attachment.
    RunAttachment,
    /// `examples/…`: an example payload or attachment.
    Example,
}

impl OrphanKind {
    /// Every kind.
    pub const ALL: [Self; 2] = [Self::RunAttachment, Self::Example];

    /// The key prefix of the kind.
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::RunAttachment => keys::ATTACHMENTS,
            Self::Example => keys::EXAMPLES,
        }
    }

    /// A short label for logs and metrics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RunAttachment => "run_attachment",
            Self::Example => "example",
        }
    }
}

/// What a run attachment key names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunAttachmentKey {
    /// The workspace.
    pub workspace_id: WorkspaceId,
    /// The run.
    pub run_id: RunId,
}

/// Parses `attachments/{workspace}/{yyyy}/{mm}/{dd}/{run}/{event}/{part}`.
pub fn parse_run_attachment_key(key: &str) -> Option<RunAttachmentKey> {
    let segments: Vec<&str> = key.split('/').collect();
    let [kind, _, _, _, _, run, _, _] = segments.as_slice() else {
        return None;
    };
    if *kind != keys::ATTACHMENTS {
        return None;
    }
    Some(RunAttachmentKey {
        workspace_id: keys::workspace_of(key)?,
        run_id: run.parse().ok()?,
    })
}

/// What an example blob key names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExampleBlobKey {
    /// The workspace.
    pub workspace_id: WorkspaceId,
    /// The dataset.
    pub dataset_id: DatasetId,
    /// The example.
    pub example_id: ExampleId,
    /// The write request that uploaded it.
    pub upload: Uuid,
}

/// Parses `examples/{workspace}/{dataset}/{example}/{upload}/…`.
pub fn parse_example_blob_key(key: &str) -> Option<ExampleBlobKey> {
    let segments: Vec<&str> = key.split('/').collect();
    let (kind, dataset, example, upload) = match segments.as_slice() {
        [kind, _, dataset, example, upload, _] | [kind, _, dataset, example, upload, _, _] => {
            (*kind, *dataset, *example, *upload)
        }
        _ => return None,
    };
    if kind != keys::EXAMPLES {
        return None;
    }
    Some(ExampleBlobKey {
        workspace_id: keys::workspace_of(key)?,
        dataset_id: dataset.parse().ok()?,
        example_id: example.parse().ok()?,
        upload: Uuid::try_parse(upload).ok()?,
    })
}

impl BlobStore {
    /// The keys of the blobs of `kind` last modified before `before`, as
    /// a stream (the listing is never held whole).
    pub fn stale_blobs(
        &self,
        kind: OrphanKind,
        before: Timestamp,
    ) -> BoxStream<'_, Result<String, BlobError>> {
        let before = before.to_datetime();
        self.backend()
            .list(Some(&Path::from(kind.prefix())))
            .map_err(|err| BlobError::store("orphan list", err))
            .try_filter_map(move |meta| async move {
                Ok((meta.last_modified < before).then(|| meta.location.to_string()))
            })
            .boxed()
    }

    /// Deletes the orphaned blob `key`: only a run attachment or an
    /// example blob; one already gone is not an error.
    pub async fn delete_orphan(&self, key: &str) -> Result<(), BlobError> {
        if parse_run_attachment_key(key).is_none() && parse_example_blob_key(key).is_none() {
            return Err(BlobError::ForeignKey);
        }
        match self.delete(key).await {
            Ok(()) | Err(BlobError::NotFound) => Ok(()),
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use futures_util::TryStreamExt as _;

    use super::*;

    const WS: &str = "01a17e76-9c64-738e-9cc4-e33934b7a2de";

    #[test]
    fn keys_of_both_kinds_parse() {
        let run = RunId::new_v7();
        let key = format!("attachments/{WS}/2026/10/29/{run}/{}/0", RunId::new_v7());
        let parsed = parse_run_attachment_key(&key).unwrap();
        assert_eq!(parsed.run_id, run);
        assert_eq!(parsed.workspace_id.to_string(), WS);
        let (dataset, example, upload) = (DatasetId::new_v7(), ExampleId::new_v7(), Uuid::now_v7());
        for key in [
            format!("examples/{WS}/{dataset}/{example}/{upload}/inputs.json.zst"),
            format!("examples/{WS}/{dataset}/{example}/{upload}/attachments/3"),
        ] {
            let parsed = parse_example_blob_key(&key).unwrap();
            assert_eq!(
                (parsed.dataset_id, parsed.example_id, parsed.upload),
                (dataset, example, upload)
            );
        }
        for bad in [
            format!("payloads/{WS}/2026/10/29/{run}/e/inputs.json.zst"),
            format!("attachments/{WS}/2026/10/29/not-a-run/e/0"),
            format!("examples/{WS}/{dataset}/{example}"),
            "health/probe".to_owned(),
        ] {
            assert!(parse_run_attachment_key(&bad).is_none(), "{bad}");
            assert!(parse_example_blob_key(&bad).is_none(), "{bad}");
        }
    }

    async fn listed(store: &BlobStore, before: Timestamp) -> Vec<String> {
        store
            .stale_blobs(OrphanKind::RunAttachment, before)
            .try_collect()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn stale_blobs_are_listed_and_only_orphan_kinds_deleted() {
        let store = BlobStore::in_memory();
        let run = RunId::new_v7();
        let attachment = format!("attachments/{WS}/2026/10/29/{run}/{}/0", RunId::new_v7());
        let payload = format!("payloads/{WS}/2026/10/29/{run}/e/inputs.json.zst");
        for key in [&attachment, &payload] {
            store.put(key, Bytes::from_static(b"x")).await.unwrap();
        }
        let past = Timestamp::now().saturating_add_micros(-60_000_000);
        let future = Timestamp::now().saturating_add_micros(60_000_000);
        // Nothing is older than a minute ago; everything is older than a
        // minute from now.
        assert!(listed(&store, past).await.is_empty());
        assert_eq!(listed(&store, future).await, vec![attachment.clone()]);

        assert!(matches!(
            store.delete_orphan(&payload).await,
            Err(BlobError::ForeignKey)
        ));
        store.delete_orphan(&attachment).await.unwrap();
        store.delete_orphan(&attachment).await.unwrap();
        assert!(listed(&store, future).await.is_empty());
    }

    #[test]
    fn orphan_kinds_have_labels() {
        assert_eq!(OrphanKind::RunAttachment.as_str(), "run_attachment");
        assert_eq!(OrphanKind::Example.as_str(), "example");
    }
}
