//! Tombstones (`docs/contracts/data-model.md` section 8.4, ADR 0034):
//! small JSON objects under `tombstones/v1/{workspace_id}/`, written
//! before a deletion is acknowledged. Replay reads them first (a listing,
//! not an archive scan), and a restored deployment applies them again.
//! They live outside archive segments, so an older binary never sees them.

use bytes::Bytes;
use futures_util::TryStreamExt as _;
use object_store::path::Path;
use orrery_core::ids::{ProjectId, TraceId, WorkspaceId};
use orrery_core::time::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::BlobError;
use crate::keys;
use crate::store::BlobStore;

/// The largest tombstone read back.
const MAX_TOMBSTONE_BYTES: u64 = 16 * 1024 * 1024;

/// The most ids a tombstone object holds, so that it stays under
/// [`MAX_TOMBSTONE_BYTES`] (a UUID takes about 39 bytes of JSON).
const MAX_TOMBSTONE_IDS: usize = 100_000;

/// What was deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TombstoneKind {
    /// A deleted project.
    Project,
    /// Deleted traces.
    Traces,
    /// Crypto-shredded provider keys (`created_before` applies).
    Shred,
}

impl TombstoneKind {
    /// The kind segment of the key.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Traces => "traces",
            Self::Shred => "shred",
        }
    }
}

/// One tombstone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    /// What was deleted.
    pub kind: TombstoneKind,
    /// The project, for a project tombstone or a delete that named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// The traces of a `traces` tombstone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trace_ids: Vec<TraceId>,
    /// The runs of the traces of a `traces` tombstone, as far as they were
    /// stored when the delete was processed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run_ids: Vec<orrery_core::ids::RunId>,
    /// The feedback on them, so its update and delete records can be
    /// found in the archive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feedback_ids: Vec<orrery_core::ids::FeedbackId>,
    /// When it was deleted.
    pub deleted_at: Timestamp,
    /// Archive hours (unix hours) holding the traces, when known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hours: Vec<i64>,
    /// A `shred`: keys created before this time are shredded again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_before: Option<Timestamp>,
}

impl Tombstone {
    /// This tombstone as objects each under the read limit: every part
    /// repeats its header, and only the first lists the hours, which the
    /// scrub takes from whichever part names them.
    fn parts(&self) -> Vec<Self> {
        let chunks = |ids: usize| ids.div_ceil(MAX_TOMBSTONE_IDS).max(1);
        let count = chunks(self.trace_ids.len())
            .max(chunks(self.run_ids.len()))
            .max(chunks(self.feedback_ids.len()));
        (0..count)
            .map(|index| {
                let slice = |len: usize| {
                    let start = index.saturating_mul(MAX_TOMBSTONE_IDS).min(len);
                    start..start.saturating_add(MAX_TOMBSTONE_IDS).min(len)
                };
                let trace_ids = slice(self.trace_ids.len());
                let run_ids = slice(self.run_ids.len());
                let feedback_ids = slice(self.feedback_ids.len());
                Self {
                    kind: self.kind,
                    project_id: self.project_id,
                    trace_ids: self.trace_ids.get(trace_ids).unwrap_or_default().to_vec(),
                    run_ids: self.run_ids.get(run_ids).unwrap_or_default().to_vec(),
                    feedback_ids: self
                        .feedback_ids
                        .get(feedback_ids)
                        .unwrap_or_default()
                        .to_vec(),
                    deleted_at: self.deleted_at,
                    hours: if index == 0 {
                        self.hours.clone()
                    } else {
                        Vec::new()
                    },
                    created_before: self.created_before,
                }
            })
            .collect()
    }
}

/// What a workspace erasure leaves behind: only the id and time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErasureMarker {
    /// The erased workspace.
    pub workspace_id: WorkspaceId,
    /// When the erasure started.
    pub erased_at: Timestamp,
}

/// Prefixes of one workspace that an erasure removes.
fn workspace_prefixes(workspace: WorkspaceId) -> [String; 5] {
    [
        format!("{}/{}/{workspace}", keys::ARCHIVE, keys::ARCHIVE_VERSION),
        format!(
            "{}/{}/{workspace}",
            keys::TOMBSTONES,
            keys::TOMBSTONE_VERSION
        ),
        format!("{}/{workspace}", keys::PAYLOADS),
        format!("{}/{workspace}", keys::ATTACHMENTS),
        format!("{}/{workspace}", keys::EXAMPLES),
    ]
}

impl BlobStore {
    /// Writes the erasure marker of `workspace`.
    pub async fn put_erasure_marker(&self, marker: &ErasureMarker) -> Result<(), BlobError> {
        let json =
            serde_json::to_vec(marker).map_err(|_| BlobError::Internal("marker encoding"))?;
        self.put(&keys::erasure_key(marker.workspace_id), Bytes::from(json))
            .await
    }

    /// Every erasure marker.
    pub async fn list_erasure_markers(&self) -> Result<Vec<ErasureMarker>, BlobError> {
        let prefix = Path::from(format!("{}/v1", keys::ERASURES));
        let listed: Vec<String> = self
            .backend()
            .list(Some(&prefix))
            .map_ok(|meta| meta.location.to_string())
            .try_collect()
            .await
            .map_err(|err| BlobError::store("erasure list", err))?;
        let mut markers = Vec::with_capacity(listed.len());
        for key in listed {
            let bytes = self.get(&key, MAX_TOMBSTONE_BYTES).await?;
            markers.push(
                serde_json::from_slice(&bytes)
                    .map_err(|_| BlobError::Corrupt("invalid erasure marker"))?,
            );
        }
        Ok(markers)
    }

    /// Whether the store holds any object of `workspace` under a prefix an
    /// erasure removes.
    pub async fn workspace_has_blobs(&self, workspace: WorkspaceId) -> Result<bool, BlobError> {
        for prefix in workspace_prefixes(workspace) {
            let mut listed = self.backend().list(Some(&Path::from(prefix)));
            if listed
                .try_next()
                .await
                .map_err(|err| BlobError::store("workspace list", err))?
                .is_some()
            {
                return Ok(true);
            }
        }
        let needle = format!("/{}/{workspace}/", keys::PAYLOADS);
        let mut listed = self.backend().list(Some(&Path::from(keys::REPLAYS)));
        while let Some(meta) = listed
            .try_next()
            .await
            .map_err(|err| BlobError::store("workspace list", err))?
        {
            if meta.location.to_string().contains(&needle) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Deletes everything of `workspace` from the store: its archive,
    /// tombstones, payloads, attachments, examples and fresh-replay
    /// payloads. The erasure marker stays. Returns the objects removed.
    pub async fn delete_workspace_blobs(&self, workspace: WorkspaceId) -> Result<u64, BlobError> {
        let mut removed = 0_u64;
        let prefixes = workspace_prefixes(workspace);
        let replay_needle = format!("/{}/{workspace}/", keys::PAYLOADS);
        for prefix in prefixes {
            removed += self.delete_listed(&Path::from(prefix), None).await?;
        }
        removed += self
            .delete_listed(&Path::from(keys::REPLAYS), Some(replay_needle.as_str()))
            .await?;
        Ok(removed)
    }

    /// The fresh replays that have written payloads (the first path
    /// segment under `replays/`).
    pub async fn list_replays(&self) -> Result<Vec<String>, BlobError> {
        let prefix = Path::from(keys::REPLAYS);
        let listing = self
            .backend()
            .list_with_delimiter(Some(&prefix))
            .await
            .map_err(|err| BlobError::store("replay list", err))?;
        Ok(listing
            .common_prefixes
            .iter()
            .filter_map(|path| path.filename().map(str::to_owned))
            .collect())
    }

    /// Deletes every object under `prefix` (those containing `needle`
    /// when given); how many.
    async fn delete_listed(&self, prefix: &Path, needle: Option<&str>) -> Result<u64, BlobError> {
        let listed: Vec<String> = self
            .backend()
            .list(Some(prefix))
            .map_ok(|meta| meta.location.to_string())
            .try_collect()
            .await
            .map_err(|err| BlobError::store("workspace list", err))?;
        let mut removed = 0_u64;
        for key in listed {
            if needle.is_some_and(|needle| !key.contains(needle)) {
                continue;
            }
            match self.delete(&key).await {
                Ok(()) | Err(BlobError::NotFound) => removed += 1,
                Err(err) => return Err(err),
            }
        }
        Ok(removed)
    }

    /// Writes a tombstone, as several objects when it is too large for
    /// one; returns the first key once all are durable. Each write is a
    /// new key, so a retry leaves a second identical tombstone, which
    /// replay and the reconcile treat as one.
    pub async fn put_tombstone(
        &self,
        workspace: WorkspaceId,
        tombstone: &Tombstone,
    ) -> Result<String, BlobError> {
        let mut first = None;
        for part in tombstone.parts() {
            let key = keys::tombstone_key(workspace, tombstone.kind.as_str(), Uuid::now_v7());
            let json =
                serde_json::to_vec(&part).map_err(|_| BlobError::Internal("tombstone encoding"))?;
            self.put(&key, Bytes::from(json)).await?;
            first.get_or_insert(key);
        }
        first.ok_or(BlobError::Internal("a tombstone with no part"))
    }

    /// Every tombstone of `workspace`, in key order.
    pub async fn list_tombstones(
        &self,
        workspace: WorkspaceId,
    ) -> Result<Vec<Tombstone>, BlobError> {
        Ok(self
            .list_tombstone_entries(workspace)
            .await?
            .into_iter()
            .map(|(_, tombstone)| tombstone)
            .collect())
    }

    /// Every tombstone of `workspace` with its key, in key order.
    pub async fn list_tombstone_entries(
        &self,
        workspace: WorkspaceId,
    ) -> Result<Vec<(String, Tombstone)>, BlobError> {
        let prefix = Path::from(format!(
            "{}/{}/{workspace}",
            keys::TOMBSTONES,
            keys::TOMBSTONE_VERSION
        ));
        let mut listed: Vec<String> = self
            .backend()
            .list(Some(&prefix))
            .map_ok(|meta| meta.location.to_string())
            .try_collect()
            .await
            .map_err(|err| BlobError::store("tombstone list", err))?;
        listed.sort_unstable();
        let mut tombstones = Vec::with_capacity(listed.len());
        for key in listed {
            let bytes = self.get(&key, MAX_TOMBSTONE_BYTES).await?;
            tombstones.push((
                key,
                serde_json::from_slice(&bytes)
                    .map_err(|_| BlobError::Corrupt("invalid tombstone"))?,
            ));
        }
        Ok(tombstones)
    }

    /// The workspaces that have tombstones.
    pub async fn list_tombstone_workspaces(&self) -> Result<Vec<WorkspaceId>, BlobError> {
        let prefix = Path::from(format!("{}/{}", keys::TOMBSTONES, keys::TOMBSTONE_VERSION));
        let listing = self
            .backend()
            .list_with_delimiter(Some(&prefix))
            .await
            .map_err(|err| BlobError::store("tombstone list", err))?;
        Ok(listing
            .common_prefixes
            .iter()
            .filter_map(|path| path.filename()?.parse().ok())
            .collect())
    }

    /// The traces and runs deleted in `workspace`, from its tombstones.
    pub async fn tombstoned_ids(
        &self,
        workspace: WorkspaceId,
    ) -> Result<
        (
            std::collections::HashSet<TraceId>,
            std::collections::HashSet<orrery_core::ids::RunId>,
        ),
        BlobError,
    > {
        let mut traces = std::collections::HashSet::new();
        let mut runs = std::collections::HashSet::new();
        for tombstone in self.list_tombstones(workspace).await? {
            if tombstone.kind == TombstoneKind::Traces {
                traces.extend(tombstone.trace_ids);
                runs.extend(tombstone.run_ids);
            }
        }
        Ok((traces, runs))
    }

    /// The traces deleted in `workspace`, from its tombstones.
    pub async fn tombstoned_traces(
        &self,
        workspace: WorkspaceId,
    ) -> Result<std::collections::HashSet<TraceId>, BlobError> {
        Ok(self
            .list_tombstones(workspace)
            .await?
            .into_iter()
            .filter(|t| t.kind == TombstoneKind::Traces)
            .flat_map(|t| t.trace_ids)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tombstones_round_trip_in_key_order_per_workspace() {
        let store = BlobStore::in_memory();
        let workspace = WorkspaceId::new_v7();
        let other = WorkspaceId::new_v7();
        let trace = TraceId::new_v7();
        let first = Tombstone {
            kind: TombstoneKind::Traces,
            project_id: Some(ProjectId::new_v7()),
            trace_ids: vec![trace],
            run_ids: Vec::new(),
            feedback_ids: Vec::new(),
            deleted_at: Timestamp::now(),
            hours: vec![493_000],
            created_before: None,
        };
        store.put_tombstone(workspace, &first).await.unwrap();
        store
            .put_tombstone(
                workspace,
                &Tombstone {
                    kind: TombstoneKind::Project,
                    trace_ids: Vec::new(),
                    hours: Vec::new(),
                    ..first.clone()
                },
            )
            .await
            .unwrap();
        assert_eq!(store.list_tombstones(other).await.unwrap(), vec![]);
        let listed = store.list_tombstones(workspace).await.unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[1], first);
        assert!(
            store
                .tombstoned_traces(workspace)
                .await
                .unwrap()
                .contains(&trace)
        );
    }

    #[tokio::test]
    async fn a_tombstone_past_the_read_limit_is_stored_in_parts_and_read_back() {
        let store = BlobStore::in_memory();
        let workspace = WorkspaceId::new_v7();
        let trace = TraceId::new_v7();
        let runs: Vec<_> = (0..500_000)
            .map(|_| orrery_core::ids::RunId::new_v7())
            .collect();
        let tombstone = Tombstone {
            kind: TombstoneKind::Traces,
            project_id: Some(ProjectId::new_v7()),
            trace_ids: vec![trace],
            run_ids: runs.clone(),
            feedback_ids: Vec::new(),
            deleted_at: Timestamp::now(),
            hours: vec![493_000],
            created_before: None,
        };
        store.put_tombstone(workspace, &tombstone).await.unwrap();
        let listed = store.list_tombstones(workspace).await.unwrap();
        assert_eq!(listed.len(), 5, "five parts of at most 100,000 ids");
        assert_eq!(
            listed
                .iter()
                .flat_map(|t| t.run_ids.iter().copied())
                .collect::<std::collections::HashSet<_>>()
                .len(),
            runs.len(),
        );
        let with_hours: Vec<_> = listed.iter().filter(|t| !t.hours.is_empty()).collect();
        assert_eq!(with_hours.len(), 1, "one part lists the hours");
        assert_eq!(with_hours[0].hours, vec![493_000]);
        assert!(
            store
                .tombstoned_traces(workspace)
                .await
                .unwrap()
                .contains(&trace)
        );
    }

    #[test]
    fn tombstone_keys_are_workspace_scoped_and_outside_the_archive() {
        let workspace = WorkspaceId::new_v7();
        let key = keys::tombstone_key(workspace, "traces", Uuid::now_v7());
        assert!(key.starts_with(&format!("tombstones/v1/{workspace}/traces-")));
        assert_eq!(keys::workspace_of(&key), Some(workspace));
        assert_eq!(keys::workspace_of("tombstones/v9/x/y"), None);
    }
}
