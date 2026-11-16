//! Runs queries (filters, full-text search, sort, keyset pagination) and
//! the changed-runs query, over the merged state (`runs_merged`,
//! `runs_changed_in`).

use orrery_core::error::ValidationError;
use orrery_core::filter::{CompareOp, FilterValue, RunField, RunFilter};
use orrery_core::ids::WorkspaceScope;
use orrery_core::query::{
    ChangedRunsCursor, ChangedRunsQuery, RunPage, RunQuery, RunSort, SortDirection, SortField,
};
use orrery_core::run::RunSummary;
use orrery_core::time::Timestamp;
use orrery_core::usage::Usd;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::cursor::{IdOrder, RunCursors};
use super::read_rows::{SUMMARY_COLUMNS, SummaryRow};
use super::rollup::{rolled_cte, roots_cte};
use super::sql::{Params, RUN_ID_KEY, SearchScope, Value, compile_filter, search_runs};
use super::traces::{parent_missing_sql, parented_traces_in_range};
use super::{ClickHouseStorage, classify};
use crate::error::StorageError;
use crate::storage::{RunLocation, SettledOrphan};

const CURSORS: RunCursors = RunCursors {
    bytes: "runs2",
    halves: "runs1",
};

/// The position after the last run of a page.
#[derive(Serialize, Deserialize)]
struct Position {
    /// The sort the cursor was issued for.
    field: SortField,
    direction: SortDirection,
    /// The sort value of the last run (`null` when it had none).
    value: serde_json::Value,
    start_time: i64,
    run_id: Uuid,
}

/// The sorted expression of a sort field other than `start_time`.
fn sort_column(field: SortField) -> &'static str {
    match field {
        SortField::StartTime => "start_time",
        SortField::LatencyMs => "latency_ms",
        SortField::TotalTokens => "total_tokens",
        SortField::TotalCost => "total_cost",
        SortField::Name => "name",
    }
}

/// The sort value of a run, as stored in a cursor.
fn sort_value(field: SortField, run: &RunSummary) -> serde_json::Value {
    use serde_json::Value as Json;
    match field {
        SortField::StartTime => Json::Null,
        SortField::LatencyMs => run.latency_ms.map_or(Json::Null, Json::from),
        SortField::TotalTokens => run.tokens.total_tokens.map_or(Json::Null, Json::from),
        SortField::TotalCost => run
            .cost
            .total_cost
            .map_or(Json::Null, |c| Json::from(c.as_nanos())),
        SortField::Name => run.name.clone().map_or(Json::Null, Json::from),
    }
}

/// A placeholder for a cursor's sort value, or `None` for `null`.
fn sort_placeholder(
    params: &mut Params,
    field: SortField,
    value: &serde_json::Value,
) -> Result<Option<String>, StorageError> {
    if value.is_null() {
        return Ok(None);
    }
    let placeholder = match field {
        SortField::StartTime => return Ok(None),
        SortField::LatencyMs => params.bind(
            "Float64",
            Value::Float(value.as_f64().ok_or(StorageError::InvalidCursor)?),
        ),
        SortField::TotalTokens => params.bind(
            "UInt64",
            Value::UInt(value.as_u64().ok_or(StorageError::InvalidCursor)?),
        ),
        SortField::TotalCost => {
            let nanos = value.as_i64().ok_or(StorageError::InvalidCursor)?;
            params.bind(
                "Decimal(18, 9)",
                Value::Text(Usd::from_nanos(nanos).to_string()),
            )
        }
        SortField::Name => params.bind(
            "String",
            Value::Text(
                value
                    .as_str()
                    .ok_or(StorageError::InvalidCursor)?
                    .to_owned(),
            ),
        ),
    };
    Ok(Some(placeholder))
}

/// `ORDER BY` of a sort: runs without a sort value last, ties by start
/// time and id in the same direction.
fn order_by(sort: RunSort, ids: IdOrder) -> String {
    let dir = match sort.direction {
        SortDirection::Asc => "ASC",
        SortDirection::Desc => "DESC",
    };
    let id = ids.column();
    match sort.field {
        SortField::StartTime => format!("start_time {dir}, {id} {dir}"),
        field => {
            let column = sort_column(field);
            format!("isNull({column}) ASC, {column} {dir}, start_time {dir}, {id} {dir}")
        }
    }
}

/// The condition selecting runs after `position` in `sort` order.
fn after(
    params: &mut Params,
    sort: RunSort,
    ids: IdOrder,
    position: &Position,
) -> Result<String, StorageError> {
    if position.field != sort.field || position.direction != sort.direction {
        return Err(StorageError::InvalidCursor);
    }
    let cmp = match sort.direction {
        SortDirection::Asc => ">",
        SortDirection::Desc => "<",
    };
    let start = params.time(Timestamp::from_micros(position.start_time));
    let run = params.bind("UUID", Value::Text(position.run_id.to_string()));
    let tie = format!(
        "(start_time, {id}) {cmp} ({start}, {run})",
        id = ids.column(),
        run = ids.value(&run)
    );
    if sort.field == SortField::StartTime {
        // The plain bound reaches the primary key through the merge; the
        // tuple comparison alone would be evaluated after it.
        let bound = match sort.direction {
            SortDirection::Asc => ">=",
            SortDirection::Desc => "<=",
        };
        return Ok(format!("start_time {bound} {start} AND {tie}"));
    }
    let column = sort_column(sort.field);
    Ok(
        match sort_placeholder(params, sort.field, &position.value)? {
            Some(value) => format!(
                "((isNotNull({column}) AND ({column} {cmp} {value} OR ({column} = {value} AND {tie}))) \
             OR isNull({column}))"
            ),
            None => format!("(isNull({column}) AND {tie})"),
        },
    )
}

/// `cursor` decoded as a run cursor, rendered into the page condition of
/// `sort` and encoded again, with the kind of the walk it decoded to (of a
/// new walk when it decodes to none) (`crate::fuzzing`).
#[cfg(feature = "fuzzing")]
pub(super) fn cursor_again(
    cursor: &str,
    sort: RunSort,
) -> (&'static str, Result<String, StorageError>) {
    match CURSORS.decode::<Position>(cursor) {
        Ok((position, ids)) => (
            CURSORS.kind(ids),
            after(&mut Params::default(), sort, ids, &position)
                .map(|_| CURSORS.encode(ids, &position)),
        ),
        Err(err) => (CURSORS.kind(IdOrder::Bytes), Err(err)),
    }
}

/// A `DateTime64(6)` literal text for a parameterized view argument.
fn view_time(time: Timestamp) -> String {
    time.to_datetime()
        .format("%Y-%m-%d %H:%M:%S%.6f")
        .to_string()
}

/// Whether a query compares or sorts token counts or costs, which are
/// rolled up (`docs/contracts/langsmith-compat.md` section 9.1).
fn needs_rollups(query: &RunQuery) -> bool {
    matches!(
        query.sort.field,
        SortField::TotalTokens | SortField::TotalCost
    ) || filter_needs_rollups(query.filter.as_ref())
}

/// Whether a filter compares token counts or costs.
pub(super) fn filter_needs_rollups(filter: Option<&RunFilter>) -> bool {
    filter.is_some_and(|filter| filter.any(&|node| node.field().is_some_and(RunField::is_usage)))
}

/// Whether a query selects root runs only: `root_only`, or a filter that
/// requires `is_root` to be true (alone or in a top-level `and`).
fn roots_only(query: &RunQuery) -> bool {
    let is_root = |node: &RunFilter| {
        matches!(
            node,
            RunFilter::Compare {
                op: CompareOp::Eq,
                field: RunField::IsRoot,
                value: FilterValue::Bool(true),
            }
        )
    };
    query.root_only
        || query.filter.as_ref().is_some_and(|filter| match filter {
            RunFilter::And(children) => children.iter().any(is_root),
            other => is_root(other),
        })
}

/// The usage columns, replaced by their rollups.
const USAGE_COLUMNS: &str =
    "prompt_tokens, completion_tokens, total_tokens, prompt_cost, completion_cost, total_cost";

/// The settings of a query over [`rolled_select`].
pub(super) const USE_ROLLUPS_SETTINGS: [(&str, &str); 2] = [
    ("max_recursive_cte_evaluation_depth", "1000"),
    ("join_use_nulls", "1"),
];

/// The `WITH` clause and the `SELECT` of the runs of `range` (conditions
/// on `runs` and the merged view alike) with their usage columns replaced
/// by their rollups. Root runs only: their trace's totals, one
/// aggregation; else each listed root uses trace totals and the other rows
/// use their selected run's rollup.
pub(super) fn rolled_select(range: &str, roots_only: bool) -> (String, String) {
    let traces =
        format!("(SELECT trace_id FROM runs WHERE workspace_id = {{ws:UUID}} AND {range})");
    let (cte, join) = if roots_only {
        (
            roots_cte(&traces),
            "LEFT JOIN roots AS r ON r.trace_id = m.trace_id",
        )
    } else {
        (
            rolled_cte(&traces),
            "LEFT JOIN rolled AS r ON r.trace_id = m.trace_id AND r.run_id = m.run_id",
        )
    };
    let roots = if roots_only { " AND m.is_root = 1" } else { "" };
    let usage = USAGE_COLUMNS
        .split(", ")
        .map(|column| {
            let value = if roots_only {
                format!("r.{column}")
            } else {
                // The selected identity can have a parent even when the
                // identity listed in this range is a root (and vice versa).
                format!("if(m.is_root = 1, r.trace_{column}, r.{column})")
            };
            format!("{value} AS {column}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    let select = format!(
        "SELECT m.* EXCEPT ({USAGE_COLUMNS}), {usage} \
         FROM runs_merged(workspace_id = {{ws:UUID}}) AS m {join} \
         WHERE {range}{roots}"
    );
    (cte, select)
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct KeyRow {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    start_micros: i64,
    #[serde(with = "clickhouse::serde::uuid")]
    trace_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    run_id: Uuid,
}

impl ClickHouseStorage {
    /// A page of runs whose conditions or order compare rolled-up usage:
    /// the page's keys are chosen over the runs of the range joined with
    /// the rollups of their traces, then the list columns are merged for
    /// those keys, and the rows are put back in the keys' order.
    #[allow(clippy::too_many_arguments)]
    async fn rolled_page(
        &self,
        scope: &WorkspaceScope,
        params: Params,
        range: &[String],
        conditions: &[String],
        order: &str,
        limit: &str,
        roots_only: bool,
    ) -> Result<Vec<RunSummary>, StorageError> {
        let workspace = scope.workspace_id().as_uuid().to_string();
        let range = range.join(" AND ");
        let (cte, select) = rolled_select(&range, roots_only);
        let sql = format!(
            "{cte} SELECT project_id, toUnixTimestamp64Micro(start_time) AS start_micros, trace_id, run_id FROM ( \
               {select}) \
             WHERE {conditions} ORDER BY {order} LIMIT {limit}",
            conditions = conditions.join(" AND "),
        );
        let page_params = params.clone();
        let mut request = params
            .apply(self.client.query_raw(&sql))
            .param("ws", &workspace);
        for (name, value) in USE_ROLLUPS_SETTINGS {
            request = request.with_setting(name, value);
        }
        let keys = request
            .fetch_all::<KeyRow>()
            .await
            .map_err(|e| classify(&e))?;
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<String> = keys.iter().map(|k| k.run_id.to_string()).collect();
        let rows = page_params
            .apply(self.client.query_raw(&format!(
                "SELECT {SUMMARY_COLUMNS} FROM runs_merged(workspace_id = {{ws:UUID}}) \
                 WHERE {range} AND run_id IN {{ids:Array(UUID)}}"
            )))
            .param("ws", &workspace)
            .param("ids", ids)
            .fetch_all::<SummaryRow>()
            .await
            .map_err(|e| classify(&e))?;
        let mut by_key: std::collections::HashMap<(Uuid, i64, Uuid, Uuid), RunSummary> = rows
            .into_iter()
            .map(|row| {
                let summary = row.into_summary()?;
                Ok((
                    (
                        summary.project_id.as_uuid(),
                        summary.start_time.as_micros(),
                        summary.trace_id.as_uuid(),
                        summary.id.as_uuid(),
                    ),
                    summary,
                ))
            })
            .collect::<Result<_, StorageError>>()?;
        let mut items: Vec<RunSummary> = keys
            .iter()
            .filter_map(|key| {
                by_key.remove(&(key.project_id, key.start_micros, key.trace_id, key.run_id))
            })
            .collect();
        self.apply_rollups(scope, &mut items.iter_mut().collect::<Vec<_>>())
            .await?;
        Ok(items)
    }

    /// The condition of a `root_only` listing over `range`: roots, and the
    /// runs of a settled rootless trace whose parent never arrived
    /// (ADR 0041).
    fn roots_condition(&self, params: &mut Params, range: &[String]) -> String {
        let settle = i64::try_from(self.config.reads.parent_settle.as_micros()).unwrap_or(i64::MAX);
        let settled = params.time(Timestamp::now().saturating_add_micros(-settle));
        let missing = parent_missing_sql(
            &parented_traces_in_range(&range.join(" AND ")),
            &settled,
            None,
        );
        format!(
            "(is_root = 1 OR (project_id, start_time, trace_id, run_id) IN \
               (SELECT project_id, start_time, trace_id, run_id FROM ({missing})))"
        )
    }

    /// A page of runs.
    pub(crate) async fn query_runs_page(
        &self,
        scope: &WorkspaceScope,
        query: &RunQuery,
    ) -> Result<RunPage, StorageError> {
        query.validate()?;
        let mut params = Params::default();
        let projects = params.projects(&query.project_ids);
        let from = params.time(query.time_range.from);
        let to = params.time(query.time_range.to);
        let range = vec![
            format!("project_id IN {projects}"),
            format!("start_time >= {from}"),
            format!("start_time < {to}"),
        ];
        let mut conditions = range.clone();
        let search_scope = SearchScope {
            projects,
            from,
            to,
            range: query.time_range,
        };
        if query.root_only {
            conditions.push(self.roots_condition(&mut params, &range));
        }
        if let Some(filter) = &query.filter {
            conditions.push(compile_filter(&mut params, filter, Some(&search_scope))?);
        }
        if let Some(text) = &query.search {
            conditions.push(search_runs(&mut params, &search_scope, text));
        }
        let mut ids = IdOrder::Bytes;
        if let Some(cursor) = &query.cursor {
            let (position, order): (Position, _) = CURSORS.decode(cursor)?;
            ids = order;
            conditions.push(after(&mut params, query.sort, ids, &position)?);
        }
        let limit = params.bind("UInt32", Value::UInt(u64::from(query.limit) + 1));
        let order = order_by(query.sort, ids);
        let mut items = if needs_rollups(query) {
            self.rolled_page(
                scope,
                params,
                &range,
                &conditions,
                &order,
                &limit,
                // A run listed for its missing parent rolls up its subtree,
                // which only the per-run rollups hold.
                roots_only(query) && !query.root_only,
            )
            .await?
        } else {
            // Late materialization: the page's keys are chosen merging only
            // the columns the conditions and the order need; the full list
            // columns are then merged for those keys alone, through the
            // primary key.
            let sql = format!(
                "SELECT {SUMMARY_COLUMNS} FROM runs_merged(workspace_id = {{ws:UUID}}) \
                 WHERE {range} AND (project_id, start_time, trace_id, run_id) IN ( \
                   SELECT project_id, start_time, trace_id, run_id FROM runs_merged(workspace_id = {{ws:UUID}}) \
                   WHERE {conditions} ORDER BY {order} LIMIT {limit}) \
                 ORDER BY {order}",
                range = range.join(" AND "),
                conditions = conditions.join(" AND "),
            );
            let rows = params
                .apply(self.client.query_raw(&sql))
                .param("ws", scope.workspace_id().as_uuid().to_string())
                .fetch_all::<SummaryRow>()
                .await
                .map_err(|e| classify(&e))?;
            let mut items = rows
                .into_iter()
                .map(SummaryRow::into_summary)
                .collect::<Result<Vec<_>, _>>()?;
            self.apply_rollups(scope, &mut items.iter_mut().collect::<Vec<_>>())
                .await?;
            items
        };

        if query.root_only {
            for item in &mut items {
                item.parent_missing = !item.is_root;
            }
        }
        let limit = query.limit as usize;
        let next_cursor = if items.len() > limit {
            items.truncate(limit);
            items.last().map(|last| {
                CURSORS.encode(
                    ids,
                    &Position {
                        field: query.sort.field,
                        direction: query.sort.direction,
                        value: sort_value(query.sort.field, last),
                        start_time: last.start_time.as_micros(),
                        run_id: last.id.as_uuid(),
                    },
                )
            })
        } else {
            None
        };
        if query.include_feedback_stats {
            self.attach_feedback_stats(scope, &mut items).await?;
        }
        Ok(RunPage { items, next_cursor })
    }

    /// Sets the feedback stats of every run (empty when it has none).
    pub(crate) async fn attach_feedback_stats(
        &self,
        scope: &WorkspaceScope,
        runs: &mut [RunSummary],
    ) -> Result<(), StorageError> {
        let locations: Vec<RunLocation> = runs.iter().map(RunLocation::of).collect();
        let mut stats = self.run_feedback_stats(scope, &locations).await?;
        for run in runs {
            run.feedback_stats = Some(stats.remove(&run.id).unwrap_or_default());
        }
        Ok(())
    }

    /// Runs of a project changed after a watermark, in receive order.
    pub(crate) async fn query_changed_runs(
        &self,
        scope: &WorkspaceScope,
        query: &ChangedRunsQuery,
    ) -> Result<Vec<RunSummary>, StorageError> {
        query.validate()?;
        let mut params = Params::default();
        let mut conditions = vec!["1".to_owned()];
        if let Some(until) = query.until {
            conditions.push(format!("last_received_at <= {}", params.time(until)));
        }
        if let Some(filter) = &query.filter {
            conditions.push(compile_filter(&mut params, filter, None)?);
        }
        if let Some(after) = &query.after {
            let received = params.time(after.last_received_at);
            let start = params.time(after.start_time);
            let run = params.bind("UUID", Value::Text(after.run_id.to_string()));
            conditions.push(format!(
                "(last_received_at, start_time, {RUN_ID_KEY}) > \
                 ({received}, {start}, UUIDToNum({run}))"
            ));
        }
        let limit = params.bind("UInt32", Value::UInt(u64::from(query.limit)));
        let sql = format!(
            "SELECT {SUMMARY_COLUMNS} FROM runs_changed_in(workspace_id = {{ws:UUID}}, \
               project_ids = {{projects:Array(UUID)}}, since = {{since:DateTime64(6, 'UTC')}}) \
             WHERE {} ORDER BY last_received_at, start_time, {RUN_ID_KEY} LIMIT {limit}",
            conditions.join(" AND "),
        );
        let projects: Vec<String> = query.project_ids.iter().map(ToString::to_string).collect();
        let rows = params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("projects", projects)
            .param("since", view_time(query.since))
            .fetch_all::<SummaryRow>()
            .await
            .map_err(|e| classify(&e))?;
        rows.into_iter().map(SummaryRow::into_summary).collect()
    }

    /// Selected missing-parent summaries and their trace-receive positions,
    /// filtered, sought and limited together in one query.
    pub(crate) async fn query_settled_orphans(
        &self,
        scope: &WorkspaceScope,
        query: &ChangedRunsQuery,
    ) -> Result<Vec<SettledOrphan>, StorageError> {
        query.validate()?;
        let until = query
            .until
            .ok_or_else(|| ValidationError::new("until", "a settled scan needs an upper bound"))?;
        let mut params = Params::default();
        let projects = params.projects(&query.project_ids);
        let since = params.time(query.since);
        let until = params.time(until);
        let traces = format!(
            "(SELECT DISTINCT trace_id FROM runs WHERE workspace_id = {{ws:UUID}} \
               AND last_received_at > {since} AND last_received_at <= {until})"
        );
        let missing = parent_missing_sql(&traces, &until, Some(&since));
        let mut conditions = vec![
            format!("project_id IN {projects}"),
            format!("trace_latest_received > {since}"),
        ];
        if let Some(filter) = &query.filter {
            conditions.push(compile_filter(&mut params, filter, None)?);
        }
        if let Some(after) = query.after {
            let received = params.time(after.last_received_at);
            let start = params.time(after.start_time);
            let run = params.bind("UUID", Value::Text(after.run_id.to_string()));
            conditions.push(format!(
                "(trace_latest_received, start_time, {RUN_ID_KEY}) > \
                   ({received}, {start}, UUIDToNum({run}))"
            ));
        }
        let limit = params.bind("UInt32", Value::UInt(u64::from(query.limit)));
        let sql = format!(
            "WITH missing AS ({missing}) \
             SELECT {SUMMARY_COLUMNS}, trace_latest_received FROM ( \
               SELECT r.*, m.trace_latest_received \
               FROM runs_merged(workspace_id = {{ws:UUID}}) AS r \
               INNER JOIN missing AS m USING (project_id, start_time, trace_id, run_id)) \
             WHERE {} ORDER BY trace_latest_received, start_time, {RUN_ID_KEY}, \
               UUIDToNum(project_id), UUIDToNum(trace_id) LIMIT {limit}",
            conditions.join(" AND "),
        );
        let rows = params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .fetch_all::<(SummaryRow, i64)>()
            .await
            .map_err(|e| classify(&e))?;
        rows.into_iter()
            .map(|(row, trace_latest)| {
                let mut run = row.into_summary()?;
                run.parent_missing = true;
                Ok(SettledOrphan {
                    position: ChangedRunsCursor {
                        last_received_at: Timestamp::from_micros(trace_latest),
                        start_time: run.start_time,
                        run_id: run.id,
                    },
                    run,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_put_missing_values_last() {
        let sort = RunSort {
            field: SortField::LatencyMs,
            direction: SortDirection::Asc,
        };
        assert_eq!(
            order_by(sort, IdOrder::Bytes),
            "isNull(latency_ms) ASC, latency_ms ASC, start_time ASC, UUIDToNum(run_id) ASC"
        );
        assert_eq!(
            order_by(RunSort::default(), IdOrder::Bytes),
            "start_time DESC, UUIDToNum(run_id) DESC"
        );
        assert_eq!(
            order_by(RunSort::default(), IdOrder::Halves),
            "start_time DESC, run_id DESC"
        );
    }

    #[test]
    fn a_position_compares_as_its_walk_is_ordered() {
        let position = Position {
            field: SortField::StartTime,
            direction: SortDirection::Desc,
            value: serde_json::Value::Null,
            start_time: 0,
            run_id: Uuid::nil(),
        };
        let mut params = Params::default();
        let bytes = after(&mut params, RunSort::default(), IdOrder::Bytes, &position).unwrap();
        assert!(
            bytes.contains("(start_time, UUIDToNum(run_id)) < ")
                && bytes.contains(", UUIDToNum({p1:UUID}))"),
            "{bytes}"
        );
        let mut params = Params::default();
        let halves = after(&mut params, RunSort::default(), IdOrder::Halves, &position).unwrap();
        assert!(halves.contains("(start_time, run_id) < "), "{halves}");
        assert!(!halves.contains("UUIDToNum"), "{halves}");
    }

    #[test]
    fn cursors_must_match_the_sort() {
        let position = Position {
            field: SortField::Name,
            direction: SortDirection::Desc,
            value: serde_json::Value::from("x"),
            start_time: 0,
            run_id: Uuid::nil(),
        };
        let mut params = Params::default();
        assert!(matches!(
            after(&mut params, RunSort::default(), IdOrder::Bytes, &position),
            Err(StorageError::InvalidCursor)
        ));
        let name_sort = RunSort {
            field: SortField::Name,
            direction: SortDirection::Desc,
        };
        let condition = after(&mut params, name_sort, IdOrder::Bytes, &position).unwrap();
        assert!(condition.contains("name < {p2:String}"), "{condition}");
        let bad_value = Position {
            value: serde_json::Value::from(3),
            ..position
        };
        assert!(after(&mut params, name_sort, IdOrder::Bytes, &bad_value).is_err());
    }

    #[test]
    fn view_times_are_clickhouse_literals() {
        assert_eq!(
            view_time(Timestamp::parse("2026-10-27T17:44:24.932410Z").unwrap()),
            "2026-10-27 17:44:24.932410"
        );
    }

    fn plain_query() -> RunQuery {
        RunQuery::new(
            vec![orrery_core::ids::ProjectId::from_uuid(Uuid::from_u128(1))],
            orrery_core::query::TimeRange {
                from: Timestamp::from_micros(0),
                to: Timestamp::from_micros(10),
            },
        )
    }

    fn filtered(value: serde_json::Value) -> RunQuery {
        let mut query = plain_query();
        query.filter = Some(serde_json::from_value(value).unwrap());
        query
    }

    #[test]
    fn roots_only_is_the_flag_or_a_required_true_is_root() {
        let is_root = serde_json::json!({"op": "eq", "field": "is_root", "value": true});
        let other = serde_json::json!({"op": "eq", "field": "name", "value": "x"});
        assert!(!roots_only(&plain_query()));
        let mut root_only = plain_query();
        root_only.root_only = true;
        assert!(roots_only(&root_only));
        assert!(roots_only(&filtered(is_root.clone())));
        assert!(roots_only(&filtered(
            serde_json::json!({"op": "and", "filters": [other, is_root]})
        )));
        // Each of these still lets a non-root run through.
        for filter in [
            serde_json::json!({"op": "eq", "field": "is_root", "value": false}),
            serde_json::json!({"op": "neq", "field": "is_root", "value": true}),
            serde_json::json!({"op": "or", "filters": [
                {"op": "eq", "field": "is_root", "value": true},
                {"op": "eq", "field": "name", "value": "x"},
            ]}),
        ] {
            assert!(!roots_only(&filtered(filter.clone())), "{filter}");
        }
    }

    #[test]
    fn only_usage_comparisons_read_the_rollups() {
        assert!(!needs_rollups(&plain_query()));
        assert!(!needs_rollups(&filtered(
            serde_json::json!({"op": "eq", "field": "name", "value": "x"})
        )));
        for field in [SortField::TotalTokens, SortField::TotalCost] {
            let mut query = plain_query();
            query.sort.field = field;
            assert!(needs_rollups(&query), "{field:?}");
        }
        assert!(needs_rollups(&filtered(serde_json::json!({
            "op": "not", "filter": {"op": "gt", "field": "total_tokens", "value": 1}
        }))));
    }
}
