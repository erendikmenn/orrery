//! Annotation items and expiring reservations. Every mutation acquires
//! the queue lock before item locks, including deletion and submission.

use orrery_core::ids::{AnnotationItemId, AnnotationQueueId, WorkspaceScope};
use orrery_core::page::Page;
use sqlx::PgConnection;
use sqlx::types::Json;

use super::model::{AnnotationItem, ItemTarget};
use super::queues::AnnotationQueues;
use crate::{
    MetaError,
    cursor::{self, Cursor},
};

/// Filters for native and SDK item pages.
#[derive(Clone, Debug, Default)]
pub struct ItemFilter {
    /// Native status, exactly pending, completed or skipped.
    pub status: Option<String>,
    /// SDK status, exactly `needs_my_review`, `needs_others_review` or completed.
    pub sdk_status: Option<String>,
    /// Principal used for SDK reservation filtering.
    pub reviewer: Option<String>,
    /// SDK lists only run items.
    pub runs_only: bool,
    /// Native keyset cursor (oldest first).
    pub cursor: Option<String>,
    /// SDK offset.
    pub offset: u32,
    /// Page size, clamped to 200.
    pub limit: u32,
}

impl AnnotationQueues<'_> {
    /// Removes the items of `traces` from every queue of the workspace:
    /// their runs are being deleted (ADR 0034). Returns how many.
    pub async fn delete_items_of_traces(
        &self,
        scope: &WorkspaceScope,
        traces: &[orrery_core::ids::TraceId],
    ) -> Result<u64, MetaError> {
        let ids: Vec<uuid::Uuid> = traces
            .iter()
            .map(orrery_core::ids::TraceId::as_uuid)
            .collect();
        let result = sqlx::query(
            "DELETE FROM annotation_queue_items WHERE workspace_id = $1 AND trace_id = ANY($2)",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(&ids)
        .execute(self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Lists items oldest first. The caller verifies that the queue is live.
    pub async fn items(
        &self,
        scope: &WorkspaceScope,
        queue: AnnotationQueueId,
        filter: &ItemFilter,
    ) -> Result<Page<AnnotationItem>, MetaError> {
        let after = filter.cursor.as_deref().map(Cursor::decode).transpose()?;
        let limit = filter.limit.clamp(1, 200);
        let rows: Vec<Json<AnnotationItem>> = sqlx::query_scalar(
            "SELECT to_jsonb(i) FROM annotation_queue_items i \
             WHERE workspace_id=$1 AND queue_id=$2 \
               AND EXISTS (SELECT 1 FROM projects p WHERE p.id=i.project_id AND p.workspace_id=i.workspace_id AND p.deleted_at IS NULL) \
               AND ($3::text IS NULL OR status=$3) \
               AND (NOT $4 OR target_kind='run') \
               AND ($5::timestamptz IS NULL OR (added_at,id)>($5,$6)) \
               AND ($7::text IS NULL \
                    OR ($7='completed' AND status IN ('completed','skipped')) \
                    OR ($7='needs_my_review' AND status='pending') \
                    OR ($7='needs_others_review' AND status='pending' AND reserved_until>clock_timestamp() AND reserved_by IS DISTINCT FROM $8)) \
             ORDER BY added_at,id LIMIT $9 OFFSET $10")
            .bind(scope.workspace_id().as_uuid()).bind(queue.as_uuid()).bind(&filter.status).bind(filter.runs_only)
            .bind(after.map(|c|c.created_at.to_datetime())).bind(after.map(|c|c.id))
            .bind(&filter.sdk_status).bind(&filter.reviewer).bind(i64::from(limit)+1).bind(i64::from(filter.offset))
            .fetch_all(self.pool).await?;
        let (items, next_cursor) =
            cursor::paginate(rows.into_iter().map(|r| r.0).collect(), limit, |i| Cursor {
                created_at: i.added_at,
                id: i.id.as_uuid(),
            });
        Ok(Page { items, next_cursor })
    }

    /// Adds already validated targets under the caller's queue lock. Every
    /// duplicate returns its existing item without resetting review state.
    pub async fn add_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        queue: AnnotationQueueId,
        targets: &[ItemTarget],
    ) -> Result<Vec<AnnotationItem>, MetaError> {
        if targets.len() > super::model::MAX_ITEMS {
            return Err(MetaError::Invalid { constraint: None });
        }
        let mut items = Vec::with_capacity(targets.len());
        for target in targets {
            let live: Option<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM projects WHERE id=$1 AND workspace_id=$2 AND deleted_at IS NULL FOR SHARE")
                .bind(target.project_id.as_uuid()).bind(scope.workspace_id().as_uuid()).fetch_optional(&mut *conn).await?;
            if live.is_none() {
                return Err(MetaError::MissingReference { constraint: None });
            }
            let row:Option<Json<AnnotationItem>>=sqlx::query_scalar(
                "INSERT INTO annotation_queue_items AS i \
                 (workspace_id,queue_id,target_kind,project_id,run_id,trace_id,run_start_time,thread_id) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT DO NOTHING RETURNING to_jsonb(i)")
                .bind(scope.workspace_id().as_uuid()).bind(queue.as_uuid()).bind(&target.target_kind)
                .bind(target.project_id.as_uuid()).bind(target.run_id.map(|id|id.as_uuid()))
                .bind(target.trace_id.map(|id|id.as_uuid())).bind(target.run_start_time.map(orrery_core::time::Timestamp::to_datetime))
                .bind(&target.thread_id).fetch_optional(&mut *conn).await?;
            let item = if let Some(row) = row {
                row.0
            } else {
                let row:Json<AnnotationItem>=sqlx::query_scalar(
                    "SELECT to_jsonb(i) FROM annotation_queue_items i WHERE workspace_id=$1 AND queue_id=$2 \
                     AND ((target_kind='run' AND run_id=$3) OR (target_kind='thread' AND project_id=$4 AND thread_id=$5))")
                    .bind(scope.workspace_id().as_uuid()).bind(queue.as_uuid()).bind(target.run_id.map(|id|id.as_uuid()))
                    .bind(target.project_id.as_uuid()).bind(&target.thread_id).fetch_one(&mut *conn).await?;
                row.0
            };
            items.push(item);
        }
        Ok(items)
    }

    /// Reserves the caller's existing item, or the oldest available item.
    /// Returns None for a missing queue or when no pending item is free;
    /// callers verify the queue under this same transaction to distinguish.
    pub async fn next_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        queue: AnnotationQueueId,
        reviewer: &str,
        seconds: u32,
    ) -> Result<Option<AnnotationItem>, MetaError> {
        let row:Option<Json<AnnotationItem>>=sqlx::query_scalar(
            "UPDATE annotation_queue_items i SET reserved_by=$3, \
                 reserved_until=clock_timestamp()+make_interval(secs=>$4::double precision) \
             WHERE workspace_id=$1 AND queue_id=$2 AND id=(\
                 SELECT id FROM annotation_queue_items candidate WHERE workspace_id=$1 AND queue_id=$2 AND status='pending' \
                   AND EXISTS (SELECT 1 FROM projects p WHERE p.id=candidate.project_id AND p.workspace_id=candidate.workspace_id AND p.deleted_at IS NULL) \
                   AND (reserved_until IS NULL OR reserved_until<=clock_timestamp() OR reserved_by=$3) \
                 ORDER BY (reserved_by=$3 AND reserved_until>clock_timestamp()) DESC NULLS LAST, added_at,id \
                 LIMIT 1 FOR UPDATE SKIP LOCKED) RETURNING to_jsonb(i)")
            .bind(scope.workspace_id().as_uuid()).bind(queue.as_uuid()).bind(reviewer).bind(f64::from(seconds))
            .fetch_optional(conn).await?;
        Ok(row.map(|r| r.0))
    }

    /// Locks a scoped item after its queue, for a serialized submission.
    pub async fn item_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        queue: AnnotationQueueId,
        id: AnnotationItemId,
    ) -> Result<Option<AnnotationItem>, MetaError> {
        let row:Option<Json<AnnotationItem>>=sqlx::query_scalar(
            "SELECT to_jsonb(i) FROM annotation_queue_items i JOIN projects p ON p.id=i.project_id AND p.workspace_id=i.workspace_id AND p.deleted_at IS NULL WHERE i.workspace_id=$1 AND i.queue_id=$2 AND i.id=$3 FOR UPDATE OF i FOR SHARE OF p")
            .bind(scope.workspace_id().as_uuid()).bind(queue.as_uuid()).bind(id.as_uuid()).fetch_optional(conn).await?;
        Ok(row.map(|r| r.0))
    }

    /// Whether no other reviewer currently owns the locked item. Database
    /// time avoids differences between API processes' wall clocks.
    pub async fn can_review_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        queue: AnnotationQueueId,
        id: AnnotationItemId,
        reviewer: &str,
    ) -> Result<bool, MetaError> {
        let available: Option<bool> = sqlx::query_scalar(
            "SELECT reserved_until IS NULL OR reserved_until<=clock_timestamp() OR reserved_by=$4 \
             FROM annotation_queue_items WHERE workspace_id=$1 AND queue_id=$2 AND id=$3",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(queue.as_uuid())
        .bind(id.as_uuid())
        .bind(reviewer)
        .fetch_optional(conn)
        .await?;
        Ok(available.unwrap_or(false))
    }

    /// Marks a locked item after all feedback succeeded. The caller commits
    /// this transaction before attempting optional example copying.
    pub async fn reviewed_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        queue: AnnotationQueueId,
        id: AnnotationItemId,
        reviewer: &str,
        status: &str,
    ) -> Result<AnnotationItem, MetaError> {
        let row:Json<AnnotationItem>=sqlx::query_scalar(
            "UPDATE annotation_queue_items i SET status=$5,reviewed_by=$4,reviewed_at=clock_timestamp(),reserved_by=NULL,reserved_until=NULL \
             WHERE workspace_id=$1 AND queue_id=$2 AND id=$3 RETURNING to_jsonb(i)")
            .bind(scope.workspace_id().as_uuid()).bind(queue.as_uuid()).bind(id.as_uuid()).bind(reviewer).bind(status)
            .fetch_one(conn).await?;
        Ok(row.0)
    }

    /// Deletes an item, optionally accepting a run id for SDK compatibility.
    /// The caller holds the queue lock to serialize with reservations/reviews.
    pub async fn remove_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        queue: AnnotationQueueId,
        id: uuid::Uuid,
        allow_run_id: bool,
    ) -> Result<bool, MetaError> {
        let result=sqlx::query("DELETE FROM annotation_queue_items WHERE workspace_id=$1 AND queue_id=$2 AND id=(SELECT id FROM annotation_queue_items WHERE workspace_id=$1 AND queue_id=$2 AND (id=$3 OR ($4 AND run_id=$3)) ORDER BY (id=$3) DESC LIMIT 1)")
            .bind(scope.workspace_id().as_uuid()).bind(queue.as_uuid()).bind(id).bind(allow_run_id).execute(conn).await?;
        Ok(result.rows_affected() > 0)
    }
}
