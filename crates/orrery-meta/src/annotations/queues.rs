//! Scoped queue settings. Mutations lock the queue before its rubric or
//! items; a review holds that same lock across its durable feedback write.

use orrery_core::ids::{AnnotationQueueId, WorkspaceScope};
use orrery_core::page::Page;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::model::{AnnotationQueue, QueueSettings};
use crate::MetaError;
use crate::cursor::{self, Cursor};

macro_rules! queue_select {
    () => { "SELECT to_jsonb(q) || jsonb_build_object(\
        'rubric_items', COALESCE((SELECT jsonb_agg(to_jsonb(r) ORDER BY position, feedback_key) \
           FROM annotation_queue_rubric_items r WHERE r.queue_id=q.id AND r.workspace_id=q.workspace_id), '[]'::jsonb), \
        'item_counts', (SELECT jsonb_build_object(\
           'pending', count(*) FILTER (WHERE status='pending'), \
           'completed', count(*) FILTER (WHERE status='completed'), \
           'skipped', count(*) FILTER (WHERE status='skipped'), \
           'reserved', count(*) FILTER (WHERE status='pending' AND reserved_until > clock_timestamp())) \
           FROM annotation_queue_items i JOIN projects p ON p.id=i.project_id AND p.workspace_id=i.workspace_id AND p.deleted_at IS NULL \
           WHERE i.queue_id=q.id AND i.workspace_id=q.workspace_id)) \
       FROM annotation_queues q " };
}

/// A scoped, bounded queue list. Native callers use a cursor; SDK callers
/// use offset pagination. The same filters are applied to both.
#[derive(Clone, Debug, Default)]
pub struct QueueFilter {
    /// Exact ids (none means all).
    pub ids: Vec<AnnotationQueueId>,
    /// Exact name.
    pub name: Option<String>,
    /// Literal substring, ignoring case.
    pub name_contains: Option<String>,
    /// Native keyset cursor.
    pub cursor: Option<String>,
    /// SDK offset.
    pub offset: u32,
    /// Maximum results, clamped to 200.
    pub limit: u32,
}

/// Metadata repository for annotation queues and their items.
#[derive(Clone, Copy, Debug)]
pub struct AnnotationQueues<'a> {
    pub(super) pool: &'a PgPool,
}

impl<'a> AnnotationQueues<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Gets a live queue and its progress in one statement.
    pub async fn get(
        &self,
        scope: &WorkspaceScope,
        id: AnnotationQueueId,
    ) -> Result<Option<AnnotationQueue>, MetaError> {
        let mut conn = self.pool.acquire().await?;
        Self::get_with(&mut conn, scope, id).await
    }

    /// Gets a queue through the caller's transaction.
    pub async fn get_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: AnnotationQueueId,
    ) -> Result<Option<AnnotationQueue>, MetaError> {
        let row: Option<Json<AnnotationQueue>> = sqlx::query_scalar(concat!(
            queue_select!(),
            "WHERE q.workspace_id=$1 AND q.id=$2 AND q.deleted_at IS NULL"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(conn)
        .await?;
        Ok(row.map(|r| r.0))
    }

    /// Locks the live queue before any mutation. Missing and foreign ids
    /// both return false, without locking another workspace's row.
    pub async fn lock_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: AnnotationQueueId,
    ) -> Result<bool, MetaError> {
        let row: Option<Uuid> = sqlx::query_scalar("SELECT id FROM annotation_queues WHERE workspace_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE")
            .bind(scope.workspace_id().as_uuid()).bind(id.as_uuid()).fetch_optional(conn).await?;
        Ok(row.is_some())
    }

    /// Lists newest queues first with a stable keyset cursor.
    pub async fn list(
        &self,
        scope: &WorkspaceScope,
        filter: &QueueFilter,
    ) -> Result<Page<AnnotationQueue>, MetaError> {
        let after = filter.cursor.as_deref().map(Cursor::decode).transpose()?;
        let limit = filter.limit.clamp(1, 200);
        let ids: Vec<Uuid> = filter.ids.iter().map(AnnotationQueueId::as_uuid).collect();
        let rows: Vec<Json<AnnotationQueue>> = sqlx::query_scalar(concat!(
            queue_select!(),
            "WHERE q.workspace_id=$1 AND q.deleted_at IS NULL \
             AND (cardinality($2::uuid[])=0 OR q.id=ANY($2)) \
             AND ($3::text IS NULL OR q.name=$3) \
             AND ($4::text IS NULL OR strpos(lower(q.name), lower($4))>0) \
             AND ($5::timestamptz IS NULL OR (q.created_at,q.id)<($5,$6)) \
             ORDER BY q.created_at DESC,q.id DESC LIMIT $7 OFFSET $8"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(&ids)
        .bind(&filter.name)
        .bind(&filter.name_contains)
        .bind(after.map(|c| c.created_at.to_datetime()))
        .bind(after.map(|c| c.id))
        .bind(i64::from(limit) + 1)
        .bind(i64::from(filter.offset))
        .fetch_all(self.pool)
        .await?;
        let (items, next_cursor) =
            cursor::paginate(rows.into_iter().map(|r| r.0).collect(), limit, |q| Cursor {
                created_at: q.created_at,
                id: q.id.as_uuid(),
            });
        Ok(Page { items, next_cursor })
    }

    /// Creates a queue and its entire rubric atomically. Settings are
    /// validated at the API boundary; constraints also protect direct callers.
    pub async fn create(
        &self,
        scope: &WorkspaceScope,
        id: AnnotationQueueId,
        settings: &QueueSettings,
    ) -> Result<AnnotationQueue, MetaError> {
        let mut tx = self.pool.begin().await?;
        Self::check_dataset_with(&mut tx, scope, settings).await?;
        sqlx::query("INSERT INTO annotation_queues (id,workspace_id,name,description,rubric_instructions,default_dataset_id,reservation_seconds) VALUES ($1,$2,$3,$4,$5,$6,$7)")
            .bind(id.as_uuid()).bind(scope.workspace_id().as_uuid()).bind(&settings.name).bind(&settings.description)
            .bind(&settings.rubric_instructions).bind(settings.default_dataset_id.map(|id|id.as_uuid()))
            .bind(i64::from(settings.reservation_seconds)).execute(&mut *tx).await?;
        Self::replace_rubric_with(&mut tx, scope, id, settings).await?;
        let queue = Self::get_with(&mut tx, scope, id)
            .await?
            .ok_or(MetaError::Corrupt("a created annotation queue disappeared"))?;
        tx.commit().await?;
        Ok(queue)
    }

    /// Replaces settings under a lock the caller already holds. This lets
    /// SDK PATCH read, merge and replace under one lock without lost updates.
    pub async fn replace_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: AnnotationQueueId,
        settings: &QueueSettings,
    ) -> Result<Option<AnnotationQueue>, MetaError> {
        Self::check_dataset_with(conn, scope, settings).await?;
        let result = sqlx::query("UPDATE annotation_queues SET name=$3,description=$4,rubric_instructions=$5,default_dataset_id=$6,reservation_seconds=$7,updated_at=clock_timestamp() WHERE workspace_id=$1 AND id=$2 AND deleted_at IS NULL")
            .bind(scope.workspace_id().as_uuid()).bind(id.as_uuid()).bind(&settings.name).bind(&settings.description)
            .bind(&settings.rubric_instructions).bind(settings.default_dataset_id.map(|id|id.as_uuid()))
            .bind(i64::from(settings.reservation_seconds)).execute(&mut *conn).await?;
        if result.rows_affected() == 0 {
            return Ok(None);
        }
        Self::replace_rubric_with(conn, scope, id, settings).await?;
        Self::get_with(conn, scope, id).await
    }

    async fn check_dataset_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        settings: &QueueSettings,
    ) -> Result<(), MetaError> {
        if let Some(dataset) = settings.default_dataset_id {
            let found: Option<Uuid> = sqlx::query_scalar("SELECT id FROM datasets WHERE workspace_id=$1 AND id=$2 AND deleted_at IS NULL FOR SHARE")
                .bind(scope.workspace_id().as_uuid()).bind(dataset.as_uuid()).fetch_optional(conn).await?;
            if found.is_none() {
                return Err(MetaError::MissingReference { constraint: None });
            }
        }
        Ok(())
    }

    async fn replace_rubric_with(
        conn: &mut PgConnection,
        scope: &WorkspaceScope,
        id: AnnotationQueueId,
        settings: &QueueSettings,
    ) -> Result<(), MetaError> {
        sqlx::query(
            "DELETE FROM annotation_queue_rubric_items WHERE workspace_id=$1 AND queue_id=$2",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .execute(&mut *conn)
        .await?;
        for (position, item) in settings.rubric_items.iter().enumerate() {
            sqlx::query("INSERT INTO annotation_queue_rubric_items (queue_id,workspace_id,feedback_key,description,value_descriptions,score_descriptions,is_required,position) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)")
                .bind(id.as_uuid()).bind(scope.workspace_id().as_uuid()).bind(&item.feedback_key).bind(&item.description)
                .bind(item.value_descriptions.as_ref().map(Json)).bind(item.score_descriptions.as_ref().map(Json))
                .bind(item.is_required).bind(i32::try_from(position).unwrap_or(i32::MAX)).execute(&mut *conn).await?;
        }
        Ok(())
    }

    /// Hard-deletes the queue, rubric and items; submitted feedback stays.
    pub async fn delete(
        &self,
        scope: &WorkspaceScope,
        id: AnnotationQueueId,
    ) -> Result<bool, MetaError> {
        let result = sqlx::query(
            "DELETE FROM annotation_queues WHERE workspace_id=$1 AND id=$2 AND deleted_at IS NULL",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(id.as_uuid())
        .execute(self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }
}
