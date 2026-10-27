//! Runs queries (filters, full-text search, sort, keyset pagination) and
//! the changed-runs query, over the merged state (`runs_merged`,
//! `runs_changed`).

use orrery_core::ids::WorkspaceScope;
use orrery_core::query::{ChangedRunsQuery, RunPage, RunQuery, RunSort, SortDirection, SortField};
use orrery_core::run::RunSummary;
use orrery_core::time::Timestamp;
use orrery_core::usage::Usd;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::read_rows::{SUMMARY_COLUMNS, SummaryRow};
use super::sql::{Params, SearchScope, Value, compile_filter, search_runs};
use super::{ClickHouseStorage, classify, cursor};
use crate::error::StorageError;

const CURSOR_KIND: &str = "runs1";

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
fn order_by(sort: RunSort) -> String {
    let dir = match sort.direction {
        SortDirection::Asc => "ASC",
        SortDirection::Desc => "DESC",
    };
    match sort.field {
        SortField::StartTime => format!("start_time {dir}, run_id {dir}"),
        field => {
            let column = sort_column(field);
            format!("isNull({column}) ASC, {column} {dir}, start_time {dir}, run_id {dir}")
        }
    }
}

/// The condition selecting runs after `position` in `sort` order.
fn after(params: &mut Params, sort: RunSort, position: &Position) -> Result<String, StorageError> {
    if position.field != sort.field || position.direction != sort.direction {
        return Err(StorageError::InvalidCursor);
    }
    let cmp = match sort.direction {
        SortDirection::Asc => ">",
        SortDirection::Desc => "<",
    };
    let start = params.time(Timestamp::from_micros(position.start_time));
    let run = params.bind("UUID", Value::Text(position.run_id.to_string()));
    let tie = format!("(start_time, run_id) {cmp} ({start}, {run})");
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

/// A `DateTime64(6)` literal text for a parameterized view argument.
fn view_time(time: Timestamp) -> String {
    time.to_datetime()
        .format("%Y-%m-%d %H:%M:%S%.6f")
        .to_string()
}

impl ClickHouseStorage {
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
        let search_scope = SearchScope { projects, from, to };
        if query.root_only {
            conditions.push("is_root = 1".to_owned());
        }
        if let Some(filter) = &query.filter {
            conditions.push(compile_filter(&mut params, filter, Some(&search_scope))?);
        }
        if let Some(text) = &query.search {
            conditions.push(search_runs(&mut params, &search_scope, text));
        }
        if let Some(cursor) = &query.cursor {
            let position: Position = cursor::decode(CURSOR_KIND, cursor)?;
            conditions.push(after(&mut params, query.sort, &position)?);
        }
        let limit = params.bind("UInt32", Value::UInt(u64::from(query.limit) + 1));
        // Late materialization: the page's keys are chosen merging only the
        // columns the conditions and the order need; the full list columns
        // are then merged for those keys alone, through the primary key.
        let order = order_by(query.sort);
        let sql = format!(
            "SELECT {SUMMARY_COLUMNS} FROM runs_merged(workspace_id = {{ws:UUID}}) \
             WHERE {range} AND (start_time, run_id) IN ( \
               SELECT start_time, run_id FROM runs_merged(workspace_id = {{ws:UUID}}) \
               WHERE {conditions} ORDER BY {order} LIMIT {limit}) \
             ORDER BY {order}",
            range = range.join(" AND "),
            conditions = conditions.join(" AND "),
        );
        let select = params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string());
        let rows = select
            .fetch_all::<SummaryRow>()
            .await
            .map_err(|e| classify(&e))?;
        let mut items = rows
            .into_iter()
            .map(SummaryRow::into_summary)
            .collect::<Result<Vec<_>, _>>()?;

        let limit = query.limit as usize;
        let next_cursor = if items.len() > limit {
            items.truncate(limit);
            items.last().map(|last| {
                cursor::encode(
                    CURSOR_KIND,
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
        let ids: Vec<_> = runs.iter().map(|r| r.id).collect();
        let mut stats = self.run_feedback_stats(scope, &ids).await?;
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
                "(last_received_at, start_time, run_id) > ({received}, {start}, {run})"
            ));
        }
        let limit = params.bind("UInt32", Value::UInt(u64::from(query.limit)));
        let sql = format!(
            "SELECT {SUMMARY_COLUMNS} FROM runs_changed(workspace_id = {{ws:UUID}}, \
               project_id = {{project:UUID}}, since = {{since:DateTime64(6, 'UTC')}}) \
             WHERE {} ORDER BY last_received_at, start_time, run_id LIMIT {limit}",
            conditions.join(" AND "),
        );
        let rows = params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .param("project", query.project_id.to_string())
            .param("since", view_time(query.since))
            .fetch_all::<SummaryRow>()
            .await
            .map_err(|e| classify(&e))?;
        rows.into_iter().map(SummaryRow::into_summary).collect()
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
            order_by(sort),
            "isNull(latency_ms) ASC, latency_ms ASC, start_time ASC, run_id ASC"
        );
        assert_eq!(order_by(RunSort::default()), "start_time DESC, run_id DESC");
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
            after(&mut params, RunSort::default(), &position),
            Err(StorageError::InvalidCursor)
        ));
        let name_sort = RunSort {
            field: SortField::Name,
            direction: SortDirection::Desc,
        };
        let condition = after(&mut params, name_sort, &position).unwrap();
        assert!(condition.contains("name < {p2:String}"), "{condition}");
        let bad_value = Position {
            value: serde_json::Value::from(3),
            ..position
        };
        assert!(after(&mut params, name_sort, &bad_value).is_err());
    }

    #[test]
    fn view_times_are_clickhouse_literals() {
        assert_eq!(
            view_time(Timestamp::parse("2026-10-27T17:44:24.932410Z").unwrap()),
            "2026-10-27 17:44:24.932410"
        );
    }
}
