//! Feedback writes and reads (`feedback_v2`, migration 0008).
//!
//! Every write is a complete row with a new version (a `seq`): a create
//! keeps an existing row's target, filing and creation time, an update
//! rewrites the current row with the patch applied, a delete writes a
//! tombstone. Reads use `FINAL`, which keeps the newest version of each id
//! and drops tombstones.
//!
//! **Filing.** A row is filed (sorted) under a project and a run start
//! time, like the run it is about, so the feedback of a project's runs in
//! a start-time range is one range of the primary key. A new run entry is
//! filed under its run's stored identity, else under the project and start
//! time it names; one with neither is *unfiled* (the nil project, or its
//! project with the Unix epoch) and found through the run at read time.
//! Reads by project therefore look at the filed range and at the unfiled
//! rows, which are few: the SDKs name the project and start time of the
//! runs they score, and the runs of feedback written later are usually
//! stored. Reads of given runs' feedback match their run ids through the
//! skip index, however the feedback is filed.

use std::collections::{BTreeMap, HashMap};

use orrery_core::feedback::{
    Feedback, FeedbackChange, FeedbackQuery, FeedbackStamp, FeedbackStats, FeedbackTarget,
    MAX_LABEL_BYTES, MAX_STATS_KEYS, MAX_STATS_VALUES, NewFeedback, ProjectFeedbackStats,
    StatsAccumulator, StatsGroup, value_label,
};
use orrery_core::filter::{CompareOp, ScalarValue, ScoreCondition, ValueCondition};
use orrery_core::ids::{FeedbackId, ProjectId, RunId, WorkspaceScope};
use orrery_core::page::Page;
use orrery_core::query::TimeRange;
use orrery_core::time::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::rows::FeedbackRow;
use super::sql::{Params, SearchScope, Value, operator};
use super::{ClickHouseStorage, classify, cursor};
use crate::error::StorageError;
use crate::storage::{FeedbackWrite, RunLocation, Storage as _, WriteBatch};

/// The most entries one create may hold.
pub(crate) const MAX_FEEDBACK_PER_CREATE: usize = 1_000;

/// The table.
pub(crate) const TABLE: &str = "feedback_v2";

/// How far from its run's identity start time feedback may be filed: the
/// start time a client sends may differ from the identity's (the JS SDK
/// builds identity microseconds from a counter), so reads of runs look a
/// day around their start times.
const START_SLACK_MICROS: i64 = 86_400_000_000;

/// The columns of [`FeedbackRow`], in its order.
const COLUMNS: &str = "workspace_id, project_id, run_start_time, run_id, id, target, trace_id, \
    thread_id, key, score, score_is_bool, value, comment, correction, source_type, \
    source_user_id, source_user_name, source_metadata, source_run_id, \
    comparative_experiment_id, feedback_group_id, feedback_config, extra, is_error, \
    created_at, modified_at, version, is_deleted";

/// The project of unfiled feedback.
pub(crate) const NIL_PROJECT: &str = "toUUID('00000000-0000-0000-0000-000000000000')";
/// The start time of feedback filed at no time.
pub(crate) const NO_TIME: &str = "toDateTime64(0, 6, 'UTC')";

const CURSOR_KIND: &str = "fb1";

/// The position of a feedback page: newest first by creation time and id.
#[derive(Serialize, Deserialize)]
struct Position {
    created_at: i64,
    id: Uuid,
}

/// Run feedback of `projects` (an `IN` list) not filed at a known time:
/// filed under no project, or under one of them at the epoch.
fn unfiled(projects: &str) -> String {
    format!(
        "(target = 'run' AND (project_id = {NIL_PROJECT} \
           OR (project_id IN {projects} AND run_start_time = {NO_TIME})))"
    )
}

/// Feedback of the projects of `projects` (an `IN` list): filed under one
/// of them (when `range` is set, run feedback filed in that start-time
/// range only), or unfiled run feedback whose run is stored in one of them
/// (and started in `range`).
fn of_projects(
    params: &mut Params,
    projects: &str,
    range: Option<(Timestamp, Timestamp)>,
) -> String {
    let unfiled_rows = unfiled(projects);
    let (filed, run_range) = match range {
        Some((from, to)) => {
            let from = params.time(from);
            let to = params.time(to);
            (
                format!(
                    "(project_id IN {projects} AND target = 'run' \
                       AND run_start_time >= {from} AND run_start_time < {to})"
                ),
                format!(" AND start_time >= {from} AND start_time < {to}"),
            )
        }
        None => (format!("project_id IN {projects}"), String::new()),
    };
    format!(
        "({filed} OR ({unfiled_rows} AND run_id IN ( \
           SELECT run_id FROM runs \
           WHERE workspace_id = {{ws:UUID}} AND project_id IN {projects}{run_range} \
             AND run_id IN ( \
               SELECT run_id FROM {TABLE} \
               WHERE workspace_id = {{ws:UUID}} AND {unfiled_rows}))))"
    )
}

/// The runs with feedback on `key` (with a score that meets `score` and a
/// value that meets `value`, in one entry), as a run filter condition. `within` a query's scope, only feedback filed in its
/// projects around its start-time range, and unfiled feedback, is read;
/// the run query keeps the runs of its projects and range.
pub(crate) fn filter_sql(
    params: &mut Params,
    within: Option<&SearchScope>,
    key: &str,
    score: Option<ScoreCondition>,
    value: Option<&ValueCondition>,
) -> String {
    let key = params.bind("String", Value::Text(key.to_owned()));
    let mut condition = match score {
        Some(condition) => {
            let s = params.bind("Float64", Value::Float(condition.score));
            format!(" AND ifNull(score {} {s}, 0)", operator(condition.op))
        }
        None => String::new(),
    };
    if let Some(wanted) = value {
        // Values are stored as JSON text: numbers compare as numbers,
        // strings and booleans as their JSON texts.
        let equal = match &wanted.value {
            ScalarValue::Number(n) => format!(
                "ifNull(toFloat64OrNull(value) = {}, 0)",
                params.bind("Float64", Value::Float(*n))
            ),
            _ => format!(
                "ifNull(value IN {}, 0)",
                params.bind("Array(String)", Value::TextList(wanted.stored_texts()))
            ),
        };
        let negation = if wanted.op == CompareOp::Neq {
            "NOT "
        } else {
            ""
        };
        condition = format!("{condition} AND {negation}{equal}");
    }
    let filing = match within {
        Some(query) => {
            let from = params.time(query.range.from.saturating_add_micros(-START_SLACK_MICROS));
            let to = params.time(query.range.to.saturating_add_micros(START_SLACK_MICROS));
            format!(
                " AND ((project_id IN {projects} AND run_start_time >= {from} \
                   AND run_start_time < {to}) OR {unfiled})",
                projects = query.projects,
                unfiled = unfiled(&query.projects),
            )
        }
        None => String::new(),
    };
    format!(
        "run_id IN (SELECT run_id FROM {TABLE} FINAL \
         WHERE workspace_id = {{ws:UUID}} AND target = 'run'{filing} \
           AND key = {key}{condition})"
    )
}

/// The feedback stats of one target (`stats_group`: a run id, a thread id
/// or a target kind) and key, aggregated by ClickHouse ([`stats_sql`]).
#[derive(Debug, clickhouse::Row, Deserialize)]
pub(crate) struct FeedbackGroup {
    pub stats_group: String,
    key: String,
    n: u64,
    scored: u64,
    score_sum: f64,
    errors: u64,
    comments: u64,
    /// The most frequent stored values (JSON text) short enough for a
    /// label, with their counts.
    values: Vec<(String, u64)>,
}

impl FeedbackGroup {
    /// Adds the group to `stats`.
    pub(crate) fn add_to(&self, stats: &mut StatsAccumulator) {
        add_stats(
            stats,
            &self.key,
            [self.n, self.scored, self.errors, self.comments],
            self.score_sum,
            &self.values,
        );
    }
}

/// Adds one key's aggregates (`n`, `scored`, `errors`, `comments`), score
/// sum and counted values (stored JSON texts) to `stats`.
pub(crate) fn add_stats(
    stats: &mut StatsAccumulator,
    key: &str,
    [count, scored, errors, comments]: [u64; 4],
    score_sum: f64,
    values: &[(String, u64)],
) {
    stats.add_group(&StatsGroup {
        key,
        value_label: None,
        count,
        scored,
        score_sum,
        errors,
        comments,
    });
    for (text, count) in values {
        if let Some(label) = stored_label(Some(text)) {
            stats.add_value(key, &label, *count);
        }
    }
}

/// The feedback stats of `entries`, a subquery of feedback entries with
/// the columns `groups` (the targets the stats are of), `key`, `value`,
/// `score`, `is_error` and `comment`: per target, the
/// [`MAX_STATS_KEYS`] keys with the most entries; per key, its totals and
/// the [`MAX_STATS_VALUES`] most frequent stored values at most
/// [`MAX_LABEL_BYTES`] long. The result is bounded whatever the entries
/// hold (values are free text: they once made one stats read hundreds of
/// MiB).
pub(crate) fn stats_sql(groups: &str, entries: &str) -> String {
    format!(
        "SELECT {groups}, key, sum(g_n) AS n, sum(g_scored) AS scored, \
           sum(g_score_sum) AS score_sum, sum(g_errors) AS errors, \
           sum(g_comments) AS comments, \
           arraySlice(arraySort(v -> (-toInt64(v.2), v.1), \
             groupArrayIf((assumeNotNull(label), g_n), isNotNull(label))), \
             1, {MAX_STATS_VALUES}) AS values \
         FROM ( \
           SELECT {groups}, key, \
             if(ifNull(length(value) <= {MAX_LABEL_BYTES}, 0), value, NULL) AS label, \
             count() AS g_n, countIf(isNotNull(score)) AS g_scored, \
             sum(ifNull(score, 0)) AS g_score_sum, countIf(is_error = 1) AS g_errors, \
             countIf(isNotNull(comment) AND comment != '') AS g_comments \
           FROM ({entries}) \
           GROUP BY {groups}, key, label) \
         GROUP BY {groups}, key \
         ORDER BY {groups}, n DESC, key \
         LIMIT {MAX_STATS_KEYS} BY {groups}"
    )
}

/// The label of a stored value (JSON text) in feedback stats.
pub(crate) fn stored_label(value: Option<&str>) -> Option<String> {
    let text = value?;
    orrery_core::json::parse(text)
        .ok()
        .and_then(|value| value_label(&value))
}

/// The newest of the live rows of one id: concurrent first writes from
/// several processes may have filed it twice.
fn newest(rows: &mut Vec<Feedback>) -> Option<Feedback> {
    let position = rows
        .iter()
        .enumerate()
        .max_by_key(|(_, row)| row.version)
        .map(|(position, _)| position)?;
    Some(rows.swap_remove(position))
}

/// Where each stored run of `identities` is, preferring an identity with
/// a start (a run id stored under conflicting identities is a producer
/// error).
fn locations(
    identities: Vec<crate::storage::StoredIdentity>,
) -> HashMap<RunId, crate::storage::StoredIdentity> {
    let rank = |stored: &crate::storage::StoredIdentity| {
        let id = stored.identity;
        orrery_core::run::identity_preference(
            id.project_id,
            id.trace_id,
            id.run_id,
            id.start_time,
            stored.has_start,
            stored.last_received_at,
        )
    };
    let mut found: HashMap<RunId, crate::storage::StoredIdentity> = HashMap::new();
    for stored in identities {
        if found
            .get(&stored.identity.run_id)
            .is_none_or(|kept| rank(&stored) > rank(kept))
        {
            found.insert(stored.identity.run_id, stored);
        }
    }
    found
}

/// Of every stored version of one id, the row a create continues: the
/// newest row among the filings whose newest version is live, else the first
/// retained row by `created_at`, version and filing.
fn row_to_continue(versions: Vec<FeedbackRow>) -> Option<FeedbackRow> {
    let filing = |row: &FeedbackRow| (row.project_id, row.run_start_time, row.run_id);
    let mut current: HashMap<_, &FeedbackRow> = HashMap::new();
    for row in &versions {
        let kept = current.entry(filing(row)).or_insert(row);
        if row.version > kept.version {
            *kept = row;
        }
    }
    let live = current
        .values()
        .filter(|row| row.is_deleted == 0)
        .max_by_key(|row| row.version)
        .map(|row| (filing(row), row.version));
    let chosen = versions.iter().position(|row| {
        live.is_some_and(|(key, version)| filing(row) == key && row.version == version)
    });
    let position = chosen.or_else(|| {
        versions
            .iter()
            .enumerate()
            .min_by_key(|(_, row)| {
                (
                    row.created_at,
                    row.version,
                    row.project_id,
                    row.run_start_time,
                    row.run_id,
                )
            })
            .map(|(position, _)| position)
    })?;
    versions.into_iter().nth(position)
}

impl ClickHouseStorage {
    /// The current rows with these ids (tombstoned ones excluded), as
    /// stored: unfiled rows have no project.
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
                "SELECT {COLUMNS} FROM {TABLE} FINAL \
                 WHERE workspace_id = {{ws:UUID}} AND id IN {{ids:Array(UUID)}}"
            ))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("ids", ids)
            .fetch_all::<FeedbackRow>()
            .await
            .map_err(|e| classify(&e))?;
        rows.into_iter().map(FeedbackRow::into_feedback).collect()
    }

    /// The row a create of each of these ids continues: the newest live
    /// row, else the first retained filing, tombstones hidden by `FINAL`
    /// reads included. New writers serialize IDs and preserve these fields
    /// forever; an older binary may have left a live row at a later filing
    /// than a tombstone, and updates follow that row.
    async fn filings_to_continue(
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
                "SELECT {COLUMNS} FROM {TABLE} \
                 WHERE workspace_id = {{ws:UUID}} AND id IN {{ids:Array(UUID)}}"
            ))
            .param("ws", scope.workspace_id().to_string())
            .param("ids", ids)
            .fetch_all::<FeedbackRow>()
            .await
            .map_err(|e| classify(&e))?;
        let mut versions: HashMap<Uuid, Vec<FeedbackRow>> = HashMap::new();
        for row in rows {
            versions.entry(row.id).or_default().push(row);
        }
        versions
            .into_values()
            .filter_map(row_to_continue)
            .map(FeedbackRow::into_feedback)
            .collect()
    }

    /// Fills `project_id` of unfiled run feedback from the run's stored
    /// identity, for display.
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
        let found = locations(self.run_identities(scope, &runs).await?);
        for entry in feedback.iter_mut().filter(|f| f.project_id.is_none()) {
            entry.project_id = entry
                .run_id
                .and_then(|run| found.get(&run))
                .map(|stored| stored.identity.project_id);
        }
        Ok(())
    }

    /// Stores complete rows, at once.
    pub(crate) async fn write_feedback(
        &self,
        scope: &WorkspaceScope,
        writes: Vec<FeedbackWrite>,
    ) -> Result<(), StorageError> {
        let mut batch = WriteBatch::new(*scope);
        batch.feedback = writes;
        batch.urgent = true;
        self.write(batch).await
    }

    /// The rows a create of `entries` writes: stamped, filed, and keeping
    /// the target, filing and creation time of rows that exist (also of an
    /// entry repeated within `entries`).
    pub(crate) async fn prepare_feedback_rows(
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
        let mut filed: HashMap<FeedbackId, Feedback> = self
            .filings_to_continue(scope, &ids)
            .await?
            .into_iter()
            .map(|row| (row.id, row))
            .collect();
        let mut legacy: HashMap<FeedbackId, Feedback> = HashMap::new();
        if entries.iter().any(|e| e.legacy_filing) {
            for row in self.current_feedback(scope, &ids).await? {
                if legacy
                    .get(&row.id)
                    .is_none_or(|kept| kept.version < row.version)
                {
                    legacy.insert(row.id, row);
                }
            }
        }
        let runs: Vec<RunId> = entries
            .iter()
            .filter(|e| {
                if e.legacy_filing {
                    !legacy.contains_key(&e.id)
                } else {
                    !filed.contains_key(&e.id)
                }
            })
            .filter_map(|e| e.run_id)
            .collect();
        let found = locations(self.run_identities(scope, &runs).await?);
        let now = Timestamp::now();
        let block = self
            .seq_clock()
            .reserve(u32::try_from(entries.len()).unwrap_or(u32::MAX));
        let mut rows = Vec::with_capacity(entries.len());
        for (index, entry) in entries.into_iter().enumerate() {
            let legacy_filing = entry.legacy_filing;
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
            if let Some(current) = if legacy_filing {
                legacy.get(&row.id)
            } else {
                filed.get(&row.id)
            } {
                // The row is rewritten under the same sort key and
                // partition: its target, filing and creation are kept.
                row.run_id = current.run_id;
                row.target = current.target;
                row.project_id = current.project_id;
                row.run_start_time = current.run_start_time;
                row.created_at = current.created_at;
                if !legacy_filing {
                    row.trace_id = current.trace_id;
                    row.thread_id.clone_from(&current.thread_id);
                }
                row.modified_at = row.modified_at.max(current.created_at);
            } else if row.target == FeedbackTarget::Run {
                if let Some(stored) = row.run_id.and_then(|run| found.get(&run)) {
                    row.project_id = Some(stored.identity.project_id);
                    row.run_start_time = Some(stored.identity.start_time);
                    if !legacy_filing {
                        row.trace_id = Some(stored.identity.trace_id);
                    }
                }
            } else {
                row.run_start_time = None;
            }
            if legacy_filing {
                legacy.insert(row.id, row.clone());
            } else {
                filed.insert(row.id, row.clone());
            }
            rows.push(row);
        }
        Ok(rows)
    }

    /// Creates feedback, idempotently by id.
    pub(crate) async fn create_feedback_rows(
        &self,
        scope: &WorkspaceScope,
        entries: Vec<NewFeedback>,
    ) -> Result<Vec<Feedback>, StorageError> {
        let rows = self.prepare_feedback_rows(scope, entries).await?;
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

    /// The rows that apply `change` to the stored entry `id`, stamped
    /// with `stamp` (else a fresh version and now); none when the entry
    /// does not exist. An update rewrites the newest row; a delete
    /// tombstones every live row of the id.
    pub(crate) async fn prepare_feedback_row_change(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
        change: &FeedbackChange,
        stamp: Option<FeedbackStamp>,
    ) -> Result<Vec<FeedbackWrite>, StorageError> {
        let mut rows = self.current_feedback(scope, &[id]).await?;
        let stamp = stamp.unwrap_or_else(|| FeedbackStamp {
            at: Timestamp::now(),
            version: self.seq_clock().next(),
        });
        let stamped = |mut feedback: Feedback| {
            feedback.version = stamp.version;
            feedback.modified_at = stamp.at.max(feedback.created_at);
            feedback
        };
        Ok(match change {
            FeedbackChange::Update(update) => newest(&mut rows)
                .map(|mut feedback| {
                    update.apply(&mut feedback);
                    FeedbackWrite {
                        feedback: stamped(feedback),
                        deleted: false,
                    }
                })
                .into_iter()
                .collect(),
            FeedbackChange::Delete => rows
                .into_iter()
                .map(|feedback| FeedbackWrite {
                    feedback: stamped(feedback),
                    deleted: true,
                })
                .collect(),
        })
    }

    /// One feedback entry.
    pub(crate) async fn read_feedback(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
    ) -> Result<Option<Feedback>, StorageError> {
        let mut rows = self.current_feedback(scope, &[id]).await?;
        let mut found: Vec<Feedback> = newest(&mut rows).into_iter().collect();
        self.resolve_projects(scope, &mut found).await?;
        Ok(found.pop())
    }

    /// Applies a merge patch to an entry.
    pub(crate) async fn patch_feedback(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
        update: &orrery_core::feedback::FeedbackUpdate,
    ) -> Result<Option<Feedback>, StorageError> {
        let change = FeedbackChange::Update(update.clone());
        let writes = self
            .prepare_feedback_change(scope, id, &change, None)
            .await?;
        let mut rows: Vec<Feedback> = writes.iter().map(|w| w.feedback.clone()).collect();
        if rows.is_empty() {
            return Ok(None);
        }
        self.write_feedback(scope, writes).await?;
        self.resolve_projects(scope, &mut rows).await?;
        Ok(rows.pop())
    }

    /// Deletes an entry; `false` if it does not exist.
    pub(crate) async fn remove_feedback(
        &self,
        scope: &WorkspaceScope,
        id: FeedbackId,
    ) -> Result<bool, StorageError> {
        let writes = self
            .prepare_feedback_row_change(scope, id, &FeedbackChange::Delete, None)
            .await?;
        if writes.is_empty() {
            return Ok(false);
        }
        self.write_feedback(scope, writes).await?;
        Ok(true)
    }

    /// A page of feedback, newest first.
    pub(crate) async fn list_feedback_page(
        &self,
        scope: &WorkspaceScope,
        query: &FeedbackQuery,
    ) -> Result<Page<Feedback>, StorageError> {
        query.validate()?;
        let mut params = Params::default();
        let mut conditions = vec!["workspace_id = {ws:UUID}".to_owned()];
        if !query.run_ids.is_empty() {
            let ids: Vec<String> = query.run_ids.iter().map(ToString::to_string).collect();
            let ids = params.bind("Array(UUID)", Value::TextList(ids));
            conditions.push(format!("run_id IN {ids}"));
        }
        if let Some(trace) = query.trace_id {
            let trace = params.bind("UUID", Value::Text(trace.to_string()));
            conditions.push(format!("trace_id = {trace}"));
        }
        if let Some(project) = query.project_id {
            let projects = params.projects(&[project]);
            conditions.push(of_projects(&mut params, &projects, None));
        }
        if let Some(thread) = &query.thread_id {
            let thread = params.bind("String", Value::Text(thread.clone()));
            conditions.push(format!("target = 'thread' AND thread_id = {thread}"));
        }
        if !query.keys.is_empty() {
            let keys = params.bind("Array(String)", Value::TextList(query.keys.clone()));
            conditions.push(format!("key IN {keys}"));
        }
        if !query.source_types.is_empty() {
            let sources = query
                .source_types
                .iter()
                .map(|s| s.as_str().to_owned())
                .collect();
            let sources = params.bind("Array(String)", Value::TextList(sources));
            conditions.push(format!("source_type IN {sources}"));
        }
        let after: Option<Position> = query
            .cursor
            .as_deref()
            .map(|c| cursor::decode(CURSOR_KIND, c))
            .transpose()?;
        if let Some(after) = &after {
            let created = params.time(Timestamp::from_micros(after.created_at));
            let id = params.bind("UUID", Value::Text(after.id.to_string()));
            conditions.push(format!("(created_at, id) < ({created}, {id})"));
        }
        let limit = params.bind("UInt32", Value::UInt(u64::from(query.limit) + 1));
        let offset = params.bind("UInt32", Value::UInt(u64::from(query.offset)));
        let sql = format!(
            "SELECT {COLUMNS} FROM {TABLE} FINAL WHERE {} \
             ORDER BY created_at DESC, id DESC LIMIT {limit} OFFSET {offset}",
            conditions.join(" AND ")
        );
        let rows = params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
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

    /// Feedback stats of the given runs, per run (`stats_group` is the run
    /// id): their feedback by run id (the skip index), whatever it is
    /// filed under, so a run's stats count what `GET /feedback?run=`
    /// lists, also feedback filed under a project or start time the client
    /// named wrongly.
    pub(crate) async fn run_feedback_groups(
        &self,
        scope: &WorkspaceScope,
        runs: &[RunLocation],
    ) -> Result<Vec<FeedbackGroup>, StorageError> {
        if runs.is_empty() {
            return Ok(Vec::new());
        }
        let mut params = Params::default();
        let ids: Vec<String> = runs.iter().map(|r| r.run_id.to_string()).collect();
        let ids = params.bind("Array(UUID)", Value::TextList(ids));
        let entries = format!(
            "SELECT toString(run_id) AS stats_group, key, value, score, is_error, comment \
             FROM {TABLE} FINAL \
             WHERE workspace_id = {{ws:UUID}} AND target = 'run' AND run_id IN {ids}"
        );
        let sql = stats_sql("stats_group", &entries);
        params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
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
            .query_raw(&stats_sql(
                "stats_group",
                &format!(
                    "SELECT assumeNotNull(thread_id) AS stats_group, key, value, score, is_error, \
                       comment \
                     FROM {TABLE} FINAL \
                     WHERE workspace_id = {{ws:UUID}} AND project_id = {{project:UUID}} \
                       AND run_start_time = {NO_TIME} AND target = 'thread' \
                       AND thread_id IN {{threads:Array(String)}}"
                ),
            ))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("project", project_id.to_string())
            .param("threads", threads)
            .fetch_all::<FeedbackGroup>()
            .await
            .map_err(|e| classify(&e))
    }

    /// Feedback statistics of a project: over the feedback on its runs
    /// (filed under it, or unfiled with a run of it; started in `range`
    /// when given) and over the feedback on the project itself.
    pub(crate) async fn read_project_feedback_stats(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        range: Option<&TimeRange>,
    ) -> Result<ProjectFeedbackStats, StorageError> {
        let mut params = Params::default();
        let project = params.bind("UUID", Value::Text(project_id.to_string()));
        let projects = format!("({project})");
        let runs = of_projects(&mut params, &projects, range.map(|r| (r.from, r.to)));
        let entries = format!(
            "SELECT toString(target) AS stats_group, key, value, score, is_error, comment \
             FROM {TABLE} FINAL \
             WHERE workspace_id = {{ws:UUID}} \
               AND ((target = 'run' AND {runs}) \
                 OR (target = 'project' AND project_id = {project} \
                     AND run_start_time = {NO_TIME}))"
        );
        let sql = stats_sql("stats_group", &entries);
        let groups = params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .fetch_all::<FeedbackGroup>()
            .await
            .map_err(|e| classify(&e))?;
        let (mut on_runs, mut on_project) = (StatsAccumulator::new(), StatsAccumulator::new());
        for group in &groups {
            match group.stats_group.as_str() {
                "project" => group.add_to(&mut on_project),
                _ => group.add_to(&mut on_runs),
            }
        }
        Ok(ProjectFeedbackStats {
            runs: on_runs.finish(),
            project: on_project.finish(),
        })
    }

    /// Feedback statistics per run.
    pub(crate) async fn run_feedback_stats(
        &self,
        scope: &WorkspaceScope,
        runs: &[RunLocation],
    ) -> Result<HashMap<RunId, FeedbackStats>, StorageError> {
        let mut per_run: BTreeMap<String, StatsAccumulator> = BTreeMap::new();
        for group in self.run_feedback_groups(scope, runs).await? {
            group.add_to(per_run.entry(group.stats_group.clone()).or_default());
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

    #[test]
    fn stats_are_bounded_per_target_and_key() {
        let sql = stats_sql("g", "SELECT 1");
        for fragment in [
            format!("LIMIT {MAX_STATS_KEYS} BY g"),
            format!("1, {MAX_STATS_VALUES}) AS values"),
            format!("length(value) <= {MAX_LABEL_BYTES}"),
            "GROUP BY g, key, label".to_owned(),
        ] {
            assert!(sql.contains(&fragment), "{fragment} missing in {sql}");
        }
        let mut stats = StatsAccumulator::new();
        add_stats(
            &mut stats,
            "k",
            [3, 2, 1, 0],
            1.5,
            &[("\"good\"".to_owned(), 2), ("not json".to_owned(), 1)],
        );
        let stats = stats.finish();
        assert_eq!(stats["k"].n, 3);
        assert_eq!(stats["k"].avg, Some(0.75));
        assert_eq!(stats["k"].values, BTreeMap::from([("good".to_owned(), 2)]));
    }

    #[test]
    fn filters_read_the_filed_range_and_unfiled_feedback() {
        let mut params = Params::default();
        let projects = params.projects(&[ProjectId::from_uuid(Uuid::from_u128(1))]);
        let scope = SearchScope {
            from: params.time(Timestamp::from_micros(10)),
            to: params.time(Timestamp::from_micros(20)),
            projects,
            range: TimeRange {
                from: Timestamp::from_micros(10),
                to: Timestamp::from_micros(20),
            },
        };
        let sql = filter_sql(
            &mut params,
            Some(&scope),
            "q",
            Some(ScoreCondition {
                op: CompareOp::Lt,
                score: 0.5,
            }),
            None,
        );
        for fragment in [
            "FROM feedback_v2 FINAL",
            "project_id IN ({p0:UUID}) AND run_start_time >= ",
            "project_id = toUUID('00000000-0000-0000-0000-000000000000')",
            "run_start_time = toDateTime64(0, 6, 'UTC')",
            "ifNull(score < {p",
        ] {
            assert!(sql.contains(fragment), "{fragment} missing in {sql}");
        }
        let unscoped = filter_sql(&mut Params::default(), None, "q", None, None);
        assert!(!unscoped.contains("project_id"), "{unscoped}");
        let projects = of_projects(&mut Params::default(), "({p0:UUID})", None);
        assert!(
            projects.starts_with("(project_id IN ({p0:UUID}) OR"),
            "{projects}"
        );
    }
}
