//! Reading jobs, for users and the UI: one job, or a page of a
//! workspace's jobs newest first, filtered by kind, status, rule or
//! experiment (`GET /api/v1/jobs`); and the queue's depth for metrics.

use orrery_core::ids::{JobId, WorkspaceScope};
use orrery_core::job::JobKind;
use orrery_core::metrics::{JobStateLabels, metrics};
use orrery_meta::cursor::{Cursor, paginate};
use uuid::Uuid;

use crate::JobQueue;
use crate::error::QueueError;
use crate::model::{Fence, Job, JobFilter, JobPage, JobRow};

impl JobQueue {
    /// Job `id` of the workspace.
    pub async fn get(&self, scope: &WorkspaceScope, id: JobId) -> Result<Option<Job>, QueueError> {
        let row: Option<JobRow> = sqlx::query_as(concat!(
            "SELECT ",
            job_columns!(),
            " FROM jobs WHERE id = $1 AND workspace_id = $2"
        ))
        .bind(id.as_uuid())
        .bind(scope.workspace_id().as_uuid())
        .fetch_optional(self.pool())
        .await?;
        row.map(Job::try_from).transpose()
    }

    /// Reads a job only when `fence` still holds its lease. Worker tokens
    /// span workspaces; callers use this to discover the runner before
    /// taking its lock. A subsequent mutation must check the fence again.
    pub async fn leased_job(&self, fence: &Fence) -> Result<Job, QueueError> {
        let row: Option<JobRow> = sqlx::query_as(concat!(
            "SELECT ",
            job_columns!(),
            " FROM jobs WHERE id = $1 AND status = 'leased' \
             AND locked_by = $2 AND attempts = $3"
        ))
        .bind(fence.job_id.as_uuid())
        .bind(fence.holder.as_str())
        .bind(i32::try_from(fence.attempt).unwrap_or(i32::MAX))
        .fetch_optional(self.pool())
        .await?;
        match row {
            Some(row) => Job::try_from(row),
            None => Err(self.fence_failure(fence.job_id).await),
        }
    }

    /// A page of at most `limit` jobs of the workspace matching `filter`,
    /// newest first by creation, after `cursor`.
    pub async fn list(
        &self,
        scope: &WorkspaceScope,
        filter: &JobFilter,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<JobPage, QueueError> {
        let after = cursor.map(Cursor::decode).transpose()?;
        let kinds: Vec<String> = filter
            .kinds
            .iter()
            .map(|kind| kind.as_str().to_owned())
            .collect();
        let statuses: Vec<String> = filter
            .statuses
            .iter()
            .map(|status| status.as_str().to_owned())
            .collect();
        let rows: Vec<JobRow> = sqlx::query_as(concat!(
            "SELECT ",
            job_columns!(),
            " FROM jobs WHERE workspace_id = $1 \
               AND (cardinality($2::text[]) = 0 OR kind = ANY($2)) \
               AND (cardinality($3::text[]) = 0 OR status = ANY($3)) \
               AND ($4::uuid IS NULL OR rule_id = $4) \
               AND ($5::uuid IS NULL OR experiment_id = $5) \
               AND ($6::timestamptz IS NULL OR (created_at, id) < ($6, $7)) \
             ORDER BY created_at DESC, id DESC LIMIT $8"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(&kinds)
        .bind(&statuses)
        .bind(filter.rule_id.map(|id| id.as_uuid()))
        .bind(filter.experiment_id.map(|id| id.as_uuid()))
        .bind(after.map(|c| c.created_at.to_datetime()))
        .bind(after.map_or(Uuid::nil(), |c| c.id))
        .bind(i64::from(limit) + 1)
        .fetch_all(self.pool())
        .await?;
        let jobs = rows
            .into_iter()
            .map(Job::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let (items, next_cursor) = paginate(jobs, limit, |job| Cursor {
            created_at: job.created_at,
            id: job.id.as_uuid(),
        });
        Ok(JobPage { items, next_cursor })
    }

    /// Counts the queued and leased jobs by kind into the
    /// `orrery_queue_jobs` gauge (every workspace together). The worker
    /// role samples it periodically.
    pub async fn record_depth(&self) -> Result<(), QueueError> {
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT kind, status, count(*) FROM jobs \
             WHERE status IN ('queued', 'leased') GROUP BY kind, status",
        )
        .fetch_all(self.pool())
        .await?;
        let mut counts: std::collections::HashMap<(&'static str, &'static str), i64> =
            std::collections::HashMap::new();
        // Kinds and states without jobs read 0, not their last count.
        for kind in JobKind::KNOWN.into_iter().chain(["other"]) {
            for status in ["queued", "leased"] {
                counts.insert((kind, status), 0);
            }
        }
        for (kind, status, count) in rows {
            let kind = JobKind::new(&kind).map_or("other", |kind| kind.metric_label());
            let status = if status == "queued" {
                "queued"
            } else {
                "leased"
            };
            *counts.entry((kind, status)).or_default() += count;
        }
        for ((kind, status), count) in counts {
            metrics()
                .queue_jobs
                .get_or_create(&JobStateLabels { kind, status })
                .set(count);
        }
        Ok(())
    }
}
