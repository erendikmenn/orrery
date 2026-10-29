//! Feedback configs (`docs/contracts/data-model.md` sections 10 and 12):
//! one per workspace and feedback key, saying how the key's feedback is
//! read and which feedback it accepts.
//!
//! A config is set through the API ([`FeedbackConfigs::put`]) or by the
//! first feedback of its key that carries one ([`FeedbackConfigs::ensure`],
//! LangSmith's behavior). Annotation queue rubrics refer to configs, so a
//! config in use cannot be deleted.

use chrono::{DateTime, Utc};
use orrery_core::feedback_config::FeedbackConfig;
use orrery_core::ids::WorkspaceScope;
use orrery_core::time::Timestamp;
use sqlx::PgPool;

use crate::error::MetaError;
use crate::rows::timestamp;

/// The foreign key of annotation queue rubric items on the configs: a
/// config a rubric uses cannot be deleted.
pub const FEEDBACK_CONFIG_IN_USE_CONSTRAINT: &str =
    "annotation_queue_rubric_items_workspace_id_feedback_key_fkey";

/// The most configs one list returns.
pub const MAX_FEEDBACK_CONFIGS_PAGE: u32 = 10_000;

/// A stored feedback config.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredFeedbackConfig {
    /// The feedback key it applies to.
    pub feedback_key: String,
    /// The config.
    pub config: FeedbackConfig,
    /// Whether lower scores are better.
    pub is_lower_score_better: bool,
    /// When it was first stored.
    pub created_at: Timestamp,
    /// When it was last changed.
    pub modified_at: Timestamp,
}

/// Which configs a list returns: all of them, or those of `keys`, or
/// those whose key contains `key_contains` (case-insensitive), by key.
#[derive(Clone, Copy, Debug, Default)]
pub struct FeedbackConfigFilter<'a> {
    /// Only these keys (none: every key).
    pub keys: &'a [String],
    /// Only keys containing this text, ignoring case.
    pub key_contains: Option<&'a str>,
    /// The most configs returned (at most [`MAX_FEEDBACK_CONFIGS_PAGE`]).
    pub limit: u32,
    /// How many configs to skip.
    pub offset: u32,
}

#[derive(sqlx::FromRow)]
struct ConfigRow {
    feedback_key: String,
    config: String,
    is_lower_score_better: bool,
    created_at: DateTime<Utc>,
    modified_at: DateTime<Utc>,
}

impl TryFrom<ConfigRow> for StoredFeedbackConfig {
    type Error = MetaError;

    fn try_from(row: ConfigRow) -> Result<Self, MetaError> {
        let value: serde_json::Value = serde_json::from_str(&row.config)
            .map_err(|_| MetaError::Corrupt("feedback_configs.config is not JSON"))?;
        let config = FeedbackConfig::from_json(&value)
            .map_err(|_| MetaError::Corrupt("feedback_configs.config is not a valid config"))?;
        Ok(Self {
            feedback_key: row.feedback_key,
            config,
            is_lower_score_better: row.is_lower_score_better,
            created_at: timestamp(row.created_at),
            modified_at: timestamp(row.modified_at),
        })
    }
}

macro_rules! config_columns {
    () => {
        "feedback_key, config::text AS config, is_lower_score_better, created_at, modified_at"
    };
}

/// The `feedback_configs` repository.
#[derive(Clone, Copy, Debug)]
pub struct FeedbackConfigs<'a> {
    pool: &'a PgPool,
}

impl<'a> FeedbackConfigs<'a> {
    pub(crate) const fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// The workspace's configs that `filter` selects, by key.
    pub async fn list(
        &self,
        scope: &WorkspaceScope,
        filter: &FeedbackConfigFilter<'_>,
    ) -> Result<Vec<StoredFeedbackConfig>, MetaError> {
        let pattern = filter.key_contains.map(|text| {
            let escaped = text
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            format!("%{escaped}%")
        });
        let rows: Vec<ConfigRow> = sqlx::query_as(concat!(
            "SELECT ",
            config_columns!(),
            " FROM feedback_configs \
             WHERE workspace_id = $1 \
               AND (cardinality($2::text[]) = 0 OR feedback_key = ANY($2)) \
               AND ($3::text IS NULL OR feedback_key ILIKE $3) \
             ORDER BY feedback_key \
             LIMIT $4 OFFSET $5"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(filter.keys)
        .bind(pattern)
        .bind(i64::from(filter.limit.min(MAX_FEEDBACK_CONFIGS_PAGE)))
        .bind(i64::from(filter.offset))
        .fetch_all(self.pool)
        .await?;
        rows.into_iter()
            .map(StoredFeedbackConfig::try_from)
            .collect()
    }

    /// The configs of `keys` (absent keys have none).
    pub async fn get_many(
        &self,
        scope: &WorkspaceScope,
        keys: &[String],
    ) -> Result<Vec<StoredFeedbackConfig>, MetaError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<ConfigRow> = sqlx::query_as(concat!(
            "SELECT ",
            config_columns!(),
            " FROM feedback_configs WHERE workspace_id = $1 AND feedback_key = ANY($2)"
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(keys)
        .fetch_all(self.pool)
        .await?;
        rows.into_iter()
            .map(StoredFeedbackConfig::try_from)
            .collect()
    }

    /// Creates or replaces the config of `key`.
    pub async fn put(
        &self,
        scope: &WorkspaceScope,
        key: &str,
        config: &FeedbackConfig,
        is_lower_score_better: bool,
    ) -> Result<StoredFeedbackConfig, MetaError> {
        let row: ConfigRow = sqlx::query_as(concat!(
            "INSERT INTO feedback_configs (workspace_id, feedback_key, config, \
               is_lower_score_better) \
             VALUES ($1, $2, $3::jsonb, $4) \
             ON CONFLICT (workspace_id, feedback_key) DO UPDATE \
               SET config = excluded.config, \
                   is_lower_score_better = excluded.is_lower_score_better, \
                   modified_at = now() \
             RETURNING ",
            config_columns!()
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(key)
        .bind(config.to_json().to_string())
        .bind(is_lower_score_better)
        .fetch_one(self.pool)
        .await?;
        StoredFeedbackConfig::try_from(row)
    }

    /// The config of `key`, storing `config` first when the key has none:
    /// what the first feedback of a key that carries a config does. The
    /// result may differ from `config` when the key had one.
    pub async fn ensure(
        &self,
        scope: &WorkspaceScope,
        key: &str,
        config: &FeedbackConfig,
    ) -> Result<StoredFeedbackConfig, MetaError> {
        let inserted: Option<ConfigRow> = sqlx::query_as(concat!(
            "INSERT INTO feedback_configs (workspace_id, feedback_key, config) \
             VALUES ($1, $2, $3::jsonb) \
             ON CONFLICT (workspace_id, feedback_key) DO NOTHING \
             RETURNING ",
            config_columns!()
        ))
        .bind(scope.workspace_id().as_uuid())
        .bind(key)
        .bind(config.to_json().to_string())
        .fetch_optional(self.pool)
        .await?;
        if let Some(row) = inserted {
            return StoredFeedbackConfig::try_from(row);
        }
        self.get_many(scope, &[key.to_owned()])
            .await?
            .pop()
            .ok_or(MetaError::Corrupt(
                "a feedback config vanished while it was stored",
            ))
    }

    /// Creates a config only when absent or canonically identical. A
    /// conflicting config returns None without altering either field.
    /// Omitting direction preserves it on an existing key.
    pub async fn create_if_same(
        &self,
        scope: &WorkspaceScope,
        key: &str,
        config: &FeedbackConfig,
        direction: Option<bool>,
    ) -> Result<Option<StoredFeedbackConfig>, MetaError> {
        let row: Option<ConfigRow> = sqlx::query_as(concat!(
            "INSERT INTO feedback_configs AS c (workspace_id, feedback_key, config, is_lower_score_better) \
             VALUES ($1,$2,$3::jsonb,COALESCE($4,false)) \
             ON CONFLICT (workspace_id,feedback_key) DO UPDATE \
               SET is_lower_score_better=COALESCE($4,c.is_lower_score_better), \
                   modified_at=CASE WHEN $4 IS NOT NULL AND $4 IS DISTINCT FROM c.is_lower_score_better THEN clock_timestamp() ELSE c.modified_at END \
               WHERE c.config=excluded.config RETURNING ", config_columns!()))
            .bind(scope.workspace_id().as_uuid()).bind(key).bind(config.to_json().to_string()).bind(direction)
            .fetch_optional(self.pool).await?;
        row.map(StoredFeedbackConfig::try_from).transpose()
    }

    /// Atomically patches only supplied properties of an existing config.
    pub async fn patch(
        &self,
        scope: &WorkspaceScope,
        key: &str,
        config: Option<&FeedbackConfig>,
        direction: Option<bool>,
    ) -> Result<Option<StoredFeedbackConfig>, MetaError> {
        let row: Option<ConfigRow> = sqlx::query_as(concat!(
            "UPDATE feedback_configs SET config=COALESCE($3::jsonb,config), \
             is_lower_score_better=COALESCE($4,is_lower_score_better), modified_at=clock_timestamp() \
             WHERE workspace_id=$1 AND feedback_key=$2 RETURNING ",config_columns!()))
            .bind(scope.workspace_id().as_uuid()).bind(key).bind(config.map(|c|c.to_json().to_string())).bind(direction)
            .fetch_optional(self.pool).await?;
        row.map(StoredFeedbackConfig::try_from).transpose()
    }

    /// Pins configs while an annotation review writes feedback. Stable
    /// ordering prevents conflicting config updates from inverting locks.
    pub async fn lock_many_with(
        conn: &mut sqlx::PgConnection,
        scope: &WorkspaceScope,
        keys: &[String],
    ) -> Result<Vec<StoredFeedbackConfig>, MetaError> {
        let rows: Vec<ConfigRow> = sqlx::query_as(concat!("SELECT ",config_columns!(),
            " FROM feedback_configs WHERE workspace_id=$1 AND feedback_key=ANY($2) ORDER BY feedback_key FOR SHARE"))
            .bind(scope.workspace_id().as_uuid()).bind(keys).fetch_all(conn).await?;
        rows.into_iter()
            .map(StoredFeedbackConfig::try_from)
            .collect()
    }

    /// Deletes the config of `key`; `false` if it has none. A config that
    /// an annotation queue rubric uses is not deleted:
    /// [`MetaError::Conflict`] naming [`FEEDBACK_CONFIG_IN_USE_CONSTRAINT`].
    pub async fn delete(&self, scope: &WorkspaceScope, key: &str) -> Result<bool, MetaError> {
        let result = sqlx::query(
            "DELETE FROM feedback_configs WHERE workspace_id = $1 AND feedback_key = $2",
        )
        .bind(scope.workspace_id().as_uuid())
        .bind(key)
        .execute(self.pool)
        .await
        .map_err(|err| match MetaError::from(err) {
            MetaError::MissingReference { constraint } => MetaError::Conflict { constraint },
            other => other,
        })?;
        Ok(result.rows_affected() > 0)
    }
}
