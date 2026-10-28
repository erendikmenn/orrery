//! Model prices (`docs/contracts/data-model.md` sections 9 and 12).
//!
//! Rows are only ever added: a workspace's rows through the API, global
//! rows by seed migrations and `orrery admin sync-prices`. Ingest keeps
//! every row in memory ([`ModelPrices::all`]) and reloads them when
//! [`ModelPrices::version`] changes; the API lists a workspace's rows with
//! the global ones.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use orrery_core::ids::{ModelPriceId, WorkspaceId, WorkspaceScope};
use orrery_core::page::Page;
use orrery_core::pricing::{ModelPrice, PriceSource, UsdPerMillion};
use orrery_core::time::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use crate::cursor::{Cursor, paginate};
use crate::error::MetaError;
use crate::rows::{optional_timestamp, timestamp};

/// The most rows a workspace may add ([`ModelPrices::create`]): every
/// ingest process holds every row of every workspace, compiled.
pub const MAX_WORKSPACE_PRICES: i64 = 500;

/// The constraint a create past [`MAX_WORKSPACE_PRICES`] violates
/// ([`MetaError::Conflict`]).
pub const WORKSPACE_PRICE_LIMIT: &str = "model_prices_per_workspace";

/// A price row to add. Validated by the caller
/// ([`orrery_core::pricing::compile_pattern`] and the limits of
/// [`orrery_core::pricing`]); the table's constraints check the rest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewModelPrice {
    /// The provider it applies to; `None` for every provider.
    pub provider: Option<String>,
    /// The model name pattern.
    pub model_pattern: String,
    /// Price of input tokens.
    pub input: UsdPerMillion,
    /// Price of output tokens.
    pub output: UsdPerMillion,
    /// Prices of input token types.
    pub input_details: BTreeMap<String, UsdPerMillion>,
    /// Prices of output token types.
    pub output_details: BTreeMap<String, UsdPerMillion>,
    /// The earliest run start it applies to; `None` for always.
    pub valid_from: Option<Timestamp>,
    /// Priority among the matching rows of its scope.
    pub priority: i32,
}

/// A fingerprint of the table: it changes whenever a row is added or
/// removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PriceTableVersion {
    /// Number of rows.
    pub rows: i64,
    /// The newest `created_at`, if any.
    pub newest: Option<Timestamp>,
}

macro_rules! price_columns {
    () => {
        "id, workspace_id, provider, model_pattern, \
         input_usd_per_million::text AS input, output_usd_per_million::text AS output, \
         input_price_details::text AS input_details, \
         output_price_details::text AS output_details, \
         nullif(valid_from, '-infinity') AS valid_from, priority, created_at, source"
    };
}

#[derive(sqlx::FromRow)]
struct PriceRow {
    id: Uuid,
    workspace_id: Option<Uuid>,
    provider: Option<String>,
    model_pattern: String,
    input: String,
    output: String,
    input_details: String,
    output_details: String,
    valid_from: Option<DateTime<Utc>>,
    priority: i32,
    created_at: DateTime<Utc>,
    source: String,
}

/// A stored value that the table's constraints should have refused.
fn corrupt() -> MetaError {
    MetaError::Invalid {
        constraint: Some("model_prices".to_owned()),
    }
}

/// A breakdown stored as a JSON object of numbers.
fn details(text: &str) -> Result<BTreeMap<String, UsdPerMillion>, MetaError> {
    let object: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(text).map_err(|_| corrupt())?;
    object
        .into_iter()
        .map(|(token_type, price)| {
            let price = price
                .as_f64()
                .and_then(UsdPerMillion::from_f64)
                .ok_or_else(corrupt)?;
            Ok((token_type, price))
        })
        .collect()
}

/// A breakdown as JSON text with exact decimal prices.
fn details_json(details: &BTreeMap<String, UsdPerMillion>) -> String {
    let fields: Vec<String> = details
        .iter()
        .map(|(token_type, price)| {
            format!("{}:{price}", serde_json::Value::String(token_type.clone()))
        })
        .collect();
    format!("{{{}}}", fields.join(","))
}

impl TryFrom<PriceRow> for ModelPrice {
    type Error = MetaError;

    fn try_from(row: PriceRow) -> Result<Self, MetaError> {
        Ok(Self {
            id: ModelPriceId::from_uuid(row.id),
            workspace_id: row.workspace_id.map(WorkspaceId::from_uuid),
            provider: row.provider,
            model_pattern: row.model_pattern,
            input: UsdPerMillion::parse(&row.input).ok_or_else(corrupt)?,
            output: UsdPerMillion::parse(&row.output).ok_or_else(corrupt)?,
            input_details: details(&row.input_details)?,
            output_details: details(&row.output_details)?,
            valid_from: optional_timestamp(row.valid_from),
            priority: row.priority,
            created_at: timestamp(row.created_at),
            source: PriceSource::parse(&row.source).ok_or_else(corrupt)?,
        })
    }
}

/// Inserts a row of `workspace` (`None`: global) from `source`.
async fn insert(
    executor: impl sqlx::PgExecutor<'_>,
    workspace: Option<WorkspaceId>,
    price: &NewModelPrice,
    source: PriceSource,
) -> Result<ModelPrice, MetaError> {
    let row: PriceRow = sqlx::query_as(concat!(
        "INSERT INTO model_prices (workspace_id, provider, model_pattern, \
               input_usd_per_million, output_usd_per_million, input_price_details, \
               output_price_details, valid_from, priority, source) \
             VALUES ($1, $2, $3, $4::numeric, $5::numeric, $6::jsonb, $7::jsonb, \
               coalesce($8, '-infinity'::timestamptz), $9, $10) \
             RETURNING ",
        price_columns!()
    ))
    .bind(workspace.map(|w| w.as_uuid()))
    .bind(price.provider.as_deref())
    .bind(&price.model_pattern)
    .bind(price.input.to_string())
    .bind(price.output.to_string())
    .bind(details_json(&price.input_details))
    .bind(details_json(&price.output_details))
    .bind(price.valid_from.map(Timestamp::to_datetime))
    .bind(price.priority)
    .bind(source.as_str())
    .fetch_one(executor)
    .await?;
    ModelPrice::try_from(row)
}

/// The `model_prices` repository.
#[derive(Clone, Copy, Debug)]
pub struct ModelPrices<'a> {
    pool: &'a PgPool,
}

impl<'a> ModelPrices<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Every row of every workspace and the global ones: what the price
    /// cache of ingest holds. A system read, not a tenant's: it serves
    /// pricing in every workspace and is never returned to a client.
    pub async fn all(&self) -> Result<Vec<ModelPrice>, MetaError> {
        let rows: Vec<PriceRow> = sqlx::query_as(concat!(
            "SELECT ",
            price_columns!(),
            " FROM model_prices ORDER BY created_at, id"
        ))
        .fetch_all(self.pool)
        .await?;
        rows.into_iter().map(ModelPrice::try_from).collect()
    }

    /// The rows created at or after `since`, of every workspace and the
    /// global ones: what a reload of the price cache adds to the rows it
    /// holds.
    pub async fn created_since(&self, since: Timestamp) -> Result<Vec<ModelPrice>, MetaError> {
        let rows: Vec<PriceRow> = sqlx::query_as(concat!(
            "SELECT ",
            price_columns!(),
            " FROM model_prices WHERE created_at >= $1 ORDER BY created_at, id"
        ))
        .bind(since.to_datetime())
        .fetch_all(self.pool)
        .await?;
        rows.into_iter().map(ModelPrice::try_from).collect()
    }

    /// The table's fingerprint, read without the rows.
    pub async fn version(&self) -> Result<PriceTableVersion, MetaError> {
        let (rows, newest): (i64, Option<DateTime<Utc>>) =
            sqlx::query_as("SELECT count(*), max(created_at) FROM model_prices")
                .fetch_one(self.pool)
                .await?;
        Ok(PriceTableVersion {
            rows,
            newest: optional_timestamp(newest),
        })
    }

    /// A page of the rows that price the workspace's runs, its own and
    /// the global ones, newest first. `limit` is checked by the caller.
    pub async fn list(
        &self,
        scope: &WorkspaceScope,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<Page<ModelPrice>, MetaError> {
        let after = cursor.map(Cursor::decode).transpose()?;
        let rows: Vec<PriceRow> = sqlx::query_as(concat!(
            "SELECT ",
            price_columns!(),
            " FROM model_prices \
             WHERE (workspace_id = $1 OR workspace_id IS NULL) \
               AND ($2::timestamptz IS NULL OR (created_at, id) < ($2, $3)) \
             ORDER BY created_at DESC, id DESC \
             LIMIT $4"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(after.map(|c| c.created_at.to_datetime()))
        .bind(after.map(|c| c.id))
        .bind(i64::from(limit) + 1)
        .fetch_all(self.pool)
        .await?;
        let prices = rows
            .into_iter()
            .map(ModelPrice::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let (items, next_cursor) = paginate(prices, limit, |price| Cursor {
            created_at: price.created_at,
            id: price.id.as_uuid(),
        });
        Ok(Page { items, next_cursor })
    }

    /// Adds a row of the workspace (source `api`); a conflict on
    /// [`WORKSPACE_PRICE_LIMIT`] when the workspace has
    /// [`MAX_WORKSPACE_PRICES`] rows.
    pub async fn create(
        &self,
        scope: &WorkspaceScope,
        price: &NewModelPrice,
    ) -> Result<ModelPrice, MetaError> {
        let workspace = scope.workspace_id();
        let mut tx = self.pool.begin().await?;
        // A workspace's creates are serialized, so concurrent ones cannot
        // pass the limit together.
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtext('orrery.model_prices'), \
               hashtext($1::uuid::text))",
        )
        .bind(workspace.as_uuid())
        .execute(&mut *tx)
        .await?;
        let (rows,): (i64,) =
            sqlx::query_as("SELECT count(*) FROM model_prices WHERE workspace_id = $1")
                .bind(workspace.as_uuid())
                .fetch_one(&mut *tx)
                .await?;
        if rows >= MAX_WORKSPACE_PRICES {
            return Err(MetaError::Conflict {
                constraint: Some(WORKSPACE_PRICE_LIMIT.to_owned()),
            });
        }
        let created = insert(&mut *tx, Some(workspace), price, PriceSource::Api).await?;
        tx.commit().await?;
        Ok(created)
    }

    /// Adds a global row from `source` (a seed or an import).
    pub async fn create_global(
        &self,
        price: &NewModelPrice,
        source: PriceSource,
    ) -> Result<ModelPrice, MetaError> {
        insert(self.pool, None, price, source).await
    }

    /// Imports global rows from `source`, in one transaction: a row is
    /// added for each price whose pattern and provider have no row of that
    /// source yet, or whose newest such row has other prices (valid from
    /// `now` then, so stored costs keep the prices they were computed
    /// with). Returns the rows added.
    pub async fn import_global(
        &self,
        prices: &[NewModelPrice],
        source: PriceSource,
        now: Timestamp,
    ) -> Result<Vec<ModelPrice>, MetaError> {
        let mut tx = self.pool.begin().await?;
        // One import at a time, so two cannot add the same row.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('orrery.model_prices.import'))")
            .execute(&mut *tx)
            .await?;
        let mut added = Vec::new();
        for price in prices {
            let newest: Option<PriceRow> = sqlx::query_as(concat!(
                "SELECT ",
                price_columns!(),
                " FROM model_prices \
                 WHERE workspace_id IS NULL AND source = $1 AND model_pattern = $2 \
                   AND provider IS NOT DISTINCT FROM $3 \
                 ORDER BY created_at DESC, id DESC LIMIT 1"
            ))
            .bind(source.as_str())
            .bind(&price.model_pattern)
            .bind(price.provider.as_deref())
            .fetch_optional(&mut *tx)
            .await?;
            let newest = newest.map(ModelPrice::try_from).transpose()?;
            let valid_from = match &newest {
                Some(row)
                    if row.input == price.input
                        && row.output == price.output
                        && row.input_details == price.input_details
                        && row.output_details == price.output_details =>
                {
                    continue;
                }
                Some(_) => Some(now),
                None => price.valid_from,
            };
            let row: PriceRow = sqlx::query_as(concat!(
                "INSERT INTO model_prices (workspace_id, provider, model_pattern, \
                   input_usd_per_million, output_usd_per_million, input_price_details, \
                   output_price_details, valid_from, priority, source) \
                 VALUES (NULL, $1, $2, $3::numeric, $4::numeric, $5::jsonb, $6::jsonb, \
                   coalesce($7, '-infinity'::timestamptz), $8, $9) \
                 RETURNING ",
                price_columns!()
            ))
            .bind(price.provider.as_deref())
            .bind(&price.model_pattern)
            .bind(price.input.to_string())
            .bind(price.output.to_string())
            .bind(details_json(&price.input_details))
            .bind(details_json(&price.output_details))
            .bind(valid_from.map(Timestamp::to_datetime))
            .bind(price.priority)
            .bind(source.as_str())
            .fetch_one(&mut *tx)
            .await?;
            added.push(ModelPrice::try_from(row)?);
        }
        tx.commit().await?;
        Ok(added)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakdowns_round_trip_through_json_text() {
        let mut map = BTreeMap::new();
        map.insert(
            "cache_read".to_owned(),
            UsdPerMillion::parse("0.075").unwrap(),
        );
        map.insert("a\"b".to_owned(), UsdPerMillion::parse("1").unwrap());
        let text = details_json(&map);
        assert_eq!(text, r#"{"a\"b":1,"cache_read":0.075}"#);
        assert_eq!(details(&text).unwrap(), map);
        assert_eq!(details_json(&BTreeMap::new()), "{}");
        assert!(details("[1]").is_err());
        assert!(details(r#"{"x": "1"}"#).is_err());
        assert!(details(r#"{"x": -1}"#).is_err());
    }
}
