//! Feedback writes and reads.
//!
//! Every write is a complete row with a new version (a `seq`): a create
//! keeps an existing row's target and creation time, an update rewrites
//! the current row with the patch applied, a delete writes a tombstone.
//! Reads use `FINAL`, which keeps the newest version of each id and drops
//! tombstones.

use std::collections::{BTreeMap, HashMap};

use orrery_core::feedback::{
    Feedback, FeedbackQuery, FeedbackStats, FeedbackUpdate, NewFeedback, StatsAccumulator,
    StatsGroup, value_label,
};
use orrery_core::ids::{FeedbackId, ProjectId, RunId, WorkspaceScope};
use orrery_core::page::Page;
use orrery_core::time::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::rows::FeedbackRow;
use super::{ClickHouseStorage, classify, cursor};
use crate::error::StorageError;
use crate::storage::{FeedbackWrite, Storage as _, WriteBatch};

/// The most entries one create may hold.
pub(crate) const MAX_FEEDBACK_PER_CREATE: usize = 1_000;

const COLUMNS: &str = "workspace_id, run_id, id, project_id, target, trace_id, run_start_time, \
    thread_id, key, score, score_is_bool, value, comment, correction, source_type, \
    source_user_id, source_user_name, source_metadata, source_run_id, \
    comparative_experiment_id, feedback_group_id, feedback_config, extra, is_error, \
    created_at, modified_at, version, is_deleted";

const CURSOR_KIND: &str = "fb1";

/// The position of a feedback page: newest first by creation time and id.
#[derive(Serialize, Deserialize)]
struct Position {
    created_at: i64,
    id: Uuid,
}

/// Feedback entries of one target (`group`: a run id or a thread id), key
/// and value, aggregated by ClickHouse.
#[derive(Debug, clickhouse::Row, Deserialize)]
pub(crate) struct FeedbackGroup {
    pub group: String,
    key: String,
    value: Option<String>,
    n: u64,
    scored: u64,
    score_sum: f64,
    errors: u64,
    comments: u64,
}

impl FeedbackGroup {
    /// Adds the group to `stats`.
    pub(crate) fn add_to(&self, stats: &mut StatsAccumulator) {
        let label = stored_label(self.value.as_deref());
        stats.add_group(&StatsGroup {
            key: &self.key,
            value_label: label.as_deref(),
            count: self.n,
            scored: self.scored,
            score_sum: self.score_sum,
            errors: self.errors,
            comments: self.comments,
        });
    }
}

/// The aggregates of [`FeedbackGroup`].
const GROUP_AGGREGATES: &str = "key, value, count() AS n, countIf(isNotNull(score)) AS scored, \
    sum(ifNull(score, 0)) AS score_sum, countIf(is_error = 1) AS errors, \
    countIf(isNotNull(comment) AND comment != '') AS comments";

/// The label of a stored value (JSON text) in feedback stats.
fn stored_label(value: Option<&str>) -> Option<String> {
    let text = value?;
    serde_json::from_str(text)
        .ok()
        .and_then(|value| value_label(&value))
}

impl ClickHouseStorage {
    /// The current rows with these ids (tombstoned ones excluded).
    async fn current_feedback(
        &self,
        scope: &WorkspaceScope,
        ids: &[FeedbackId],
    ) -> Result<Vec<Feedback>, StorageError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
        let rows = self
            .client
            .query_raw(&format!(
                "SELECT {COLUMNS} FROM feedback FINAL \
                 WHERE workspace_id = {{ws:UUID}} AND id IN {{ids:Array(UUID)}}"
            ))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("ids", ids)
            .fetch_all::<FeedbackRow>()
            .await
            .map_err(|e| classify(&e))?;
        rows.into_iter().map(FeedbackRow::into_feedback).collect()
    }

    /// Fills `project_id` of run feedback from the run's stored identity.
    async fn resolve_projects(
        &self,
        scope: &WorkspaceScope,
        feedback: &mut [Feedback],
    ) -> Result<(), StorageError> {
        let runs: Vec<RunId> = feedback
            .iter()
            .filter(|f| f.project_id.is_none())
            .filter_map(|f| f.run_id)
            .collect();
        if runs.is_empty() {
            return Ok(());
        }
        let projects: HashMap<RunId, ProjectId> = self
            .run_identities(scope, &runs)
            .await?
            .into_iter()
            .map(|stored| (stored.identity.run_id, stored.identity.project_id))
            .collect();
        for entry in feedback.iter_mut().filter(|f| f.project_id.is_none()) {
            entry.project_id = entry.run_id.and_then(|run| projects.get(&run).copied());
        }
        Ok(())
    }

    async fn write_feedback(
        &self,
        scope: &WorkspaceScope,
        writes: Vec<FeedbackWrite>,
    ) -> Result<(), StorageError> {
        let mut batch = WriteBatch::new(*scope);
        batch.feedback = writes;
        batch.urgent = true;
        self.write(batch).await
    }

    /// Creates feedback, idempotently by id.
    pub(crate) async fn create_feedback_rows(
        &self,
        scope: &WorkspaceScope,
        entries: Vec<NewFeedback>,
    ) -> Result<Vec<Feedback>, StorageError> {
        if entries.len() > MAX_FEEDBACK_PER_CREATE {
            return Err(StorageError::Invalid(
                orrery_core::error::ValidationError::new(
                    "feedback",
                    format!("at most {MAX_FEEDBACK_PER_CREATE} entries per create"),
                ),
            ));
        }
        for (index, entry) in entries.iter().enumerate() {
            entry
                .validate()
                .map_err(|e| StorageError::Invalid(e.within(&format!("[{index}]"))))?;
        }
        let ids: Vec<FeedbackId> = entries.iter().map(|e| e.id).collect();
        let existing: HashMap<FeedbackId, Feedback> = self
            .current_feedback(scope, &ids)
            .await?
            .into_iter()
            .map(|f| (f.id, f))
            .collect();
        let now = Timestamp::now();
        let block = self
            .seq_clock()
            .reserve(u32::try_from(entries.len()).unwrap_or(u32::MAX));
        let mut rows = Vec::with_capacity(entries.len());
        for (index, entry) in entries.into_iter().enumerate() {
            let (at, version) = entry.written.map_or_else(
                || {
                    let version = block
                        .get(u32::try_from(index).unwrap_or(u32::MAX))
                        .unwrap_or(block.base);
                    (now, version)
                },
                |stamp| (stamp.at, stamp.version),
            );
            let mut row = entry.into_feedback(at, version)?;
            if let Some(current) = existing.get(&row.id) {
                // The row is rewritten under the same sort key and
                // partition: its target and creation time are kept.
                row.run_id = current.run_id;
                row.target = current.target;
                row.created_at = current.created_at;
                if row.project_id.is_none() {
                    row.project_id = current.project_id;
                }
            }
            rows.push(row);
        }
        self.resolve_projects(scope, &mut rows).await?;
        let writes = rows
            .iter()
            .map(|feedback| FeedbackWrite {
                feedback: feedback.clone(),
                deleted: false,
            })
            .collect();
        self.write_feedback(scope, writes).await?;
        Ok(rows)
    }

    /// One feedback entry.
    pub(crate) async fn read_feedback(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
    ) -> Result<Option<Feedback>, StorageError> {
        let mut rows = self.current_feedback(scope, &[id]).await?;
        self.resolve_projects(scope, &mut rows).await?;
        Ok(rows.pop())
    }

    /// Applies a merge patch to an entry.
    pub(crate) async fn patch_feedback(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
        update: &FeedbackUpdate,
    ) -> Result<Option<Feedback>, StorageError> {
        let Some(mut feedback) = self.current_feedback(scope, &[id]).await?.pop() else {
            return Ok(None);
        };
        update.apply(&mut feedback);
        feedback.version = self.seq_clock().next();
        feedback.modified_at = Timestamp::now().max(feedback.created_at);
        self.write_feedback(
            scope,
            vec![FeedbackWrite {
                feedback: feedback.clone(),
                deleted: false,
            }],
        )
        .await?;
        let mut rows = vec![feedback];
        self.resolve_projects(scope, &mut rows).await?;
        Ok(rows.pop())
    }

    /// Deletes an entry; `false` if it does not exist.
    pub(crate) async fn remove_feedback(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
    ) -> Result<bool, StorageError> {
        let Some(mut feedback) = self.current_feedback(scope, &[id]).await?.pop() else {
            return Ok(false);
        };
        feedback.version = self.seq_clock().next();
        feedback.modified_at = Timestamp::now().max(feedback.created_at);
        self.write_feedback(
            scope,
            vec![FeedbackWrite {
                feedback,
                deleted: true,
            }],
        )
        .await?;
        Ok(true)
    }

    /// A page of feedback, newest first.
    pub(crate) async fn list_feedback_page(
        &self,
        scope: &WorkspaceScope,
        query: &FeedbackQuery,
    ) -> Result<Page<Feedback>, StorageError> {
        query.validate()?;
        let mut conditions = vec!["workspace_id = {ws:UUID}".to_owned()];
        if !query.run_ids.is_empty() {
            conditions.push("run_id IN {run_ids:Array(UUID)}".to_owned());
        }
        if query.trace_id.is_some() {
            conditions.push("trace_id = {trace:UUID}".to_owned());
        }
        if query.project_id.is_some() {
            // Feedback whose project was not known at write time belongs
            // to the project of its run.
            conditions.push(
                "(project_id = {project:UUID} OR (project_id IS NULL AND run_id IN ( \
                   SELECT run_id FROM runs \
                   WHERE workspace_id = {ws:UUID} AND project_id = {project:UUID})))"
                    .to_owned(),
            );
        }
        if query.thread_id.is_some() {
            conditions.push("target = 'thread' AND thread_id = {thread:String}".to_owned());
        }
        if !query.keys.is_empty() {
            conditions.push("key IN {keys:Array(String)}".to_owned());
        }
        if !query.source_types.is_empty() {
            conditions.push("source_type IN {sources:Array(String)}".to_owned());
        }
        let after: Option<Position> = query
            .cursor
            .as_deref()
            .map(|c| cursor::decode(CURSOR_KIND, c))
            .transpose()?;
        if after.is_some() {
            conditions.push(
                "(created_at, id) < (fromUnixTimestamp64Micro({after_created:Int64}, 'UTC'), \
                 {after_id:UUID})"
                    .to_owned(),
            );
        }
        let sql = format!(
            "SELECT {COLUMNS} FROM feedback FINAL WHERE {} \
             ORDER BY created_at DESC, id DESC LIMIT {{limit:UInt32}}",
            conditions.join(" AND ")
        );
        let mut select = self
            .client
            .query_raw(&sql)
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("limit", query.limit + 1);
        if !query.run_ids.is_empty() {
            let ids: Vec<String> = query.run_ids.iter().map(ToString::to_string).collect();
            select = select.param("run_ids", ids);
        }
        if let Some(trace) = query.trace_id {
            select = select.param("trace", trace.to_string());
        }
        if let Some(project) = query.project_id {
            select = select.param("project", project.to_string());
        }
        if let Some(thread) = &query.thread_id {
            select = select.param("thread", thread);
        }
        if !query.keys.is_empty() {
            select = select.param("keys", &query.keys);
        }
        if !query.source_types.is_empty() {
            let sources: Vec<&str> = query.source_types.iter().map(|s| s.as_str()).collect();
            select = select.param("sources", sources);
        }
        if let Some(after) = &after {
            select = select
                .param("after_created", after.created_at)
                .param("after_id", after.id.to_string());
        }
        let rows = select
            .fetch_all::<FeedbackRow>()
            .await
            .map_err(|e| classify(&e))?;
        let mut items = rows
            .into_iter()
            .map(FeedbackRow::into_feedback)
            .collect::<Result<Vec<_>, _>>()?;
        let limit = query.limit as usize;
        let next_cursor = (items.len() > limit).then(|| {
            items.truncate(limit);
            items.last().map(|last| {
                cursor::encode(
                    CURSOR_KIND,
                    &Position {
                        created_at: last.created_at.as_micros(),
                        id: last.id.as_uuid(),
                    },
                )
            })
        });
        self.resolve_projects(scope, &mut items).await?;
        Ok(Page {
            items,
            next_cursor: next_cursor.flatten(),
        })
    }

    /// Feedback on the given runs, grouped by run (`group` is the run id),
    /// key and value.
    pub(crate) async fn run_feedback_groups(
        &self,
        scope: &WorkspaceScope,
        run_ids: &[RunId],
    ) -> Result<Vec<FeedbackGroup>, StorageError> {
        if run_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<String> = run_ids.iter().map(ToString::to_string).collect();
        self.client
            .query_raw(&format!(
                "SELECT toString(run_id) AS group, {GROUP_AGGREGATES} \
                 FROM feedback FINAL \
                 WHERE workspace_id = {{ws:UUID}} AND run_id IN {{ids:Array(UUID)}} \
                 GROUP BY run_id, key, value"
            ))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("ids", ids)
            .fetch_all::<FeedbackGroup>()
            .await
            .map_err(|e| classify(&e))
    }

    /// Thread feedback of a project's threads, grouped by thread (`group`
    /// is the thread id), key and value.
    pub(crate) async fn thread_feedback_groups(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        threads: &[String],
    ) -> Result<Vec<FeedbackGroup>, StorageError> {
        if threads.is_empty() {
            return Ok(Vec::new());
        }
        self.client
            .query_raw(&format!(
                "SELECT assumeNotNull(thread_id) AS group, {GROUP_AGGREGATES} \
                 FROM feedback FINAL \
                 WHERE workspace_id = {{ws:UUID}} AND target = 'thread' \
                   AND project_id = {{project:UUID}} AND thread_id IN {{threads:Array(String)}} \
                 GROUP BY thread_id, key, value"
            ))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("project", project_id.to_string())
            .param("threads", threads)
            .fetch_all::<FeedbackGroup>()
            .await
            .map_err(|e| classify(&e))
    }

    /// Feedback statistics per run.
    pub(crate) async fn run_feedback_stats(
        &self,
        scope: &WorkspaceScope,
        run_ids: &[RunId],
    ) -> Result<HashMap<RunId, FeedbackStats>, StorageError> {
        let mut per_run: BTreeMap<String, StatsAccumulator> = BTreeMap::new();
        for group in self.run_feedback_groups(scope, run_ids).await? {
            group.add_to(per_run.entry(group.group.clone()).or_default());
        }
        per_run
            .into_iter()
            .map(|(run, stats)| {
                let run = run
                    .parse::<RunId>()
                    .map_err(|_| StorageError::Corrupt("feedback run id".to_owned()))?;
                Ok((run, stats.finish()))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_values_are_labelled_like_the_api() {
        assert_eq!(stored_label(Some(r#""good""#)).as_deref(), Some("good"));
        assert_eq!(stored_label(Some("3")).as_deref(), Some("3"));
        assert_eq!(stored_label(Some("null")), None);
        assert_eq!(stored_label(None), None);
        assert_eq!(
            stored_label(Some(r#"{"a":1}"#)).as_deref(),
            Some(r#"{"a":1}"#)
        );
    }
}
