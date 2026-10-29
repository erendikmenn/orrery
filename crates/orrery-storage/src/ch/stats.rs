//! Project statistics over time, from the merged state.

use std::collections::HashMap;

use orrery_core::ids::{ProjectId, WorkspaceScope};
use orrery_core::query::TimeRange;
use orrery_core::stats::{ProjectStats, StatsBucket, StatsInterval, StatsQuery};
use orrery_core::time::Timestamp;
use orrery_core::usage::Usd;
use serde::Deserialize;
use uuid::Uuid;

use super::sql::{Params, Value};
use super::{ClickHouseStorage, classify};
use crate::error::StorageError;
use crate::storage::MAX_PROJECT_LOOKUP;

#[derive(Debug, clickhouse::Row, Deserialize)]
struct LastStartRow {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    last_start: i64,
}

/// Projects whose latest run start one query reads.
const LAST_START_PROJECTS_PER_QUERY: usize = 100;

/// The aggregates of one bucket. `counted` selects the runs that are
/// counted (roots only, or all), `is_model` the runs whose usage counts.
///
/// Quantiles use the portable bottom-8,192 sample (data-model section 13).
const AGGREGATES: &str = "countIf(counted) AS run_count, \
    countIf(counted AND status = 'error') AS error_count, \
    $LATENCY AS latency, $FIRST_TOKEN AS first_token_p50, \
    sumIf(ifNull(prompt_tokens, 0), is_model) AS prompt_tokens, \
    sumIf(ifNull(completion_tokens, 0), is_model) AS completion_tokens, \
    sumIf(ifNull(total_tokens, 0), is_model) AS total_tokens, \
    sumIf(prompt_cost, is_model) AS prompt_cost, \
    sumIf(completion_cost, is_model) AS completion_cost, \
    sumIf(total_cost, is_model) AS total_cost";

#[derive(Debug, clickhouse::Row, Deserialize)]
struct BucketRow {
    /// 1 for the row over the whole range, 0 for a bucket.
    total: u8,
    bucket: i64,
    run_count: u64,
    error_count: u64,
    latency: Vec<f64>,
    first_token_p50: f64,
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    /// NULL when no counted model run has a cost: unknown, not 0.
    prompt_cost: Option<i128>,
    completion_cost: Option<i128>,
    total_cost: Option<i128>,
}

/// A summed `Decimal(38, 9)` amount as dollars, saturating at the bounds.
fn usd(nanos: i128) -> Usd {
    Usd::from_nanos(i64::try_from(nanos).unwrap_or(if nanos < 0 { i64::MIN } else { i64::MAX }))
}

/// `None` for the NaN that ClickHouse quantiles return without values.
fn finite(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

impl BucketRow {
    fn into_bucket(self, start: Timestamp) -> StatsBucket {
        #[allow(clippy::cast_precision_loss)]
        let error_rate =
            (self.run_count > 0).then(|| self.error_count as f64 / self.run_count as f64);
        let counted = self.run_count > 0;
        StatsBucket {
            start,
            run_count: self.run_count,
            error_count: self.error_count,
            error_rate,
            latency_p50_ms: self
                .latency
                .first()
                .copied()
                .and_then(finite)
                .filter(|_| counted),
            latency_p99_ms: self
                .latency
                .get(1)
                .copied()
                .and_then(finite)
                .filter(|_| counted),
            first_token_p50_ms: finite(self.first_token_p50).filter(|_| counted),
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
            total_tokens: self.total_tokens,
            prompt_cost: self.prompt_cost.map(usd),
            completion_cost: self.completion_cost.map(usd),
            total_cost: self.total_cost.map(usd),
        }
    }
}

impl ClickHouseStorage {
    /// Totals and buckets of a project over a range of start time.
    pub(crate) async fn read_project_stats(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        query: &StatsQuery,
    ) -> Result<ProjectStats, StorageError> {
        query.validate()?;
        // One pass: the buckets and the totals are grouping sets of the
        // same merge of the range's runs.
        let rows = self.stats_rows(scope, project_id, query, true).await?;
        let (totals, buckets): (Vec<BucketRow>, Vec<BucketRow>) =
            rows.into_iter().partition(|row| row.total == 1);
        let mut by_start: HashMap<i64, BucketRow> =
            buckets.into_iter().map(|row| (row.bucket, row)).collect();
        let buckets = query
            .bucket_starts()
            .map(|start| match by_start.remove(&start.as_micros()) {
                Some(row) => row.into_bucket(start),
                None => StatsBucket::empty(start),
            })
            .collect();
        let totals = totals.into_iter().next().map_or_else(
            || StatsBucket::empty(query.from),
            |row| row.into_bucket(query.from),
        );
        Ok(ProjectStats {
            project_id,
            from: query.from,
            to: query.to,
            interval: query.interval,
            totals,
            buckets,
        })
    }

    /// The totals of a project over a range of start time.
    pub(crate) async fn read_project_totals(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        range: &TimeRange,
        root_only: bool,
    ) -> Result<StatsBucket, StorageError> {
        range.validate()?;
        let query = StatsQuery {
            from: range.from,
            to: range.to,
            interval: StatsInterval::default(),
            root_only,
        };
        let rows = self.stats_rows(scope, project_id, &query, false).await?;
        Ok(rows.into_iter().next().map_or_else(
            || StatsBucket::empty(range.from),
            |row| row.into_bucket(range.from),
        ))
    }

    /// The latest run start time of each project. `start_time` is part of
    /// the sort key and the same in every row of a run, so the raw rows
    /// of `runs` answer without merging, and each project's newest row is
    /// read in reverse key order: one granule per project, not every row
    /// of its lifetime ([`LAST_START_PROJECTS_PER_QUERY`] projects per
    /// query).
    pub(crate) async fn read_last_run_starts(
        &self,
        scope: &WorkspaceScope,
        project_ids: &[ProjectId],
    ) -> Result<HashMap<ProjectId, Timestamp>, StorageError> {
        if project_ids.is_empty() {
            return Ok(HashMap::new());
        }
        if project_ids.len() > MAX_PROJECT_LOOKUP {
            return Err(StorageError::Invalid(
                orrery_core::error::ValidationError::new(
                    "project_ids",
                    format!("at most {MAX_PROJECT_LOOKUP} projects per lookup"),
                ),
            ));
        }
        let mut starts = HashMap::with_capacity(project_ids.len());
        for chunk in project_ids.chunks(LAST_START_PROJECTS_PER_QUERY) {
            let mut params = Params::default();
            let newest: Vec<String> = chunk
                .iter()
                .map(|id| {
                    let project = params.bind("UUID", Value::Text(id.to_string()));
                    format!(
                        "(SELECT project_id, start_time AS last_start FROM runs \
                         WHERE workspace_id = {{ws:UUID}} AND project_id = {project} \
                         ORDER BY workspace_id DESC, project_id DESC, start_time DESC LIMIT 1)"
                    )
                })
                .collect();
            let sql = format!(
                "SELECT project_id, last_start FROM ({})",
                newest.join(" UNION ALL ")
            );
            let rows = params
                .apply(self.client.query_raw(&sql))
                .param("ws", scope.workspace_id().as_uuid().to_string())
                .fetch_all::<LastStartRow>()
                .await
                .map_err(|e| classify(&e))?;
            starts.extend(rows.into_iter().map(|row| {
                (
                    ProjectId::from_uuid(row.project_id),
                    Timestamp::from_micros(row.last_start),
                )
            }));
        }
        Ok(starts)
    }

    /// The aggregates over the whole range (`total` 1), and per bucket
    /// too when `by_bucket` (`total` 0).
    async fn stats_rows(
        &self,
        scope: &WorkspaceScope,
        project_id: ProjectId,
        query: &StatsQuery,
        by_bucket: bool,
    ) -> Result<Vec<BucketRow>, StorageError> {
        let mut params = Params::default();
        let project = params.bind("UUID", Value::Text(project_id.to_string()));
        let from = params.time(query.from);
        let to = params.time(query.to);
        let root_only = params.bind("UInt8", Value::UInt(u64::from(query.root_only)));
        let width = params.bind(
            "UInt32",
            Value::UInt(u64::try_from(query.interval.seconds()).unwrap_or(3_600)),
        );
        let (bucket, groups) = if by_bucket {
            // Floor signed microseconds explicitly: ClickHouse DateTime
            // conversions lose pre-epoch values and intDiv truncates to zero.
            let micros = "toUnixTimestamp64Micro(start_time)";
            let width = format!("(toInt64({width}) * 1000000)");
            (
                format!(
                    "(intDiv({micros}, {width}) - toInt64({micros} < 0 AND modulo({micros}, {width}) != 0)) * {width}"
                ),
                "GROUPING SETS ((bucket), ())",
            )
        } else {
            ("toInt64(0)".to_owned(), "bucket")
        };
        let total = if by_bucket {
            "toUInt8(grouping(bucket))"
        } else {
            "toUInt8(1)"
        };
        let aggregates = AGGREGATES
            .replace(
                "$LATENCY",
                &super::quantiles::aggregate("latency_ms", "quantilesExactInclusive(0.5,0.99)"),
            )
            .replace(
                "$FIRST_TOKEN",
                &super::quantiles::aggregate("first_token_ms", "quantileExactInclusive(0.5)"),
            );
        let identity = super::quantiles::IDENTITY;
        let sql = format!(
            "SELECT {total} AS total, {bucket} AS bucket, {aggregates} \
             FROM ( \
               SELECT start_time, status, latency_ms, prompt_tokens, completion_tokens, \
                      total_tokens, prompt_cost, completion_cost, total_cost, \
                      {identity} AS sample_identity, \
                      ({root_only} = 0 OR is_root = 1) AS counted, \
                      run_type IN ('llm', 'embedding') AS is_model, \
                      (toUnixTimestamp64Micro(first_token_time) \
                        - toUnixTimestamp64Micro(start_time)) / 1000. AS first_token_ms \
               FROM runs_merged(workspace_id = {{ws:UUID}}) \
               WHERE project_id = {project} AND start_time >= {from} AND start_time < {to}) \
             GROUP BY {groups} ORDER BY total, bucket"
        );
        // The merge groups by the sort key: aggregating in key order
        // holds a few runs at a time instead of every run of the range
        // (1.84 GiB to 398 MiB over 500,000 runs, for about 60 % more time).
        params
            .apply(self.client.query_raw(&sql))
            .param("ws", scope.workspace_id().as_uuid().to_string())
            .with_setting("optimize_aggregation_in_order", "1")
            .fetch_all::<BucketRow>()
            .await
            .map_err(|e| classify(&e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_quantiles_and_rates_are_null() {
        let row = BucketRow {
            total: 0,
            bucket: 0,
            run_count: 0,
            error_count: 0,
            latency: vec![f64::NAN, f64::NAN],
            first_token_p50: f64::NAN,
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 5,
            prompt_cost: None,
            completion_cost: Some(-3),
            total_cost: Some(i128::MAX),
        };
        let bucket = row.into_bucket(Timestamp::UNIX_EPOCH);
        assert_eq!(bucket.error_rate, None);
        assert_eq!(bucket.latency_p50_ms, None);
        assert_eq!(bucket.first_token_p50_ms, None);
        assert_eq!(bucket.total_tokens, 5);
        assert_eq!(bucket.prompt_cost, None);
        assert_eq!(bucket.completion_cost, Some(Usd::from_nanos(-3)));
        assert_eq!(bucket.total_cost, Some(Usd::from_nanos(i64::MAX)));
    }
}
