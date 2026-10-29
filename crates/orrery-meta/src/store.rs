//! The metadata store handle.

use sqlx::PgPool;

use crate::annotations::AnnotationQueues;
use crate::api_keys::ApiKeys;
use crate::credentials::ProviderCredentials;
use crate::datasets::Datasets;
use crate::error::MetaError;
use crate::evaluators::Evaluators;
use crate::examples::Examples;
use crate::feedback_configs::FeedbackConfigs;
use crate::model_prices::ModelPrices;
use crate::projects::Projects;
use crate::rules::EvaluatorRules;
use crate::runners::ExperimentRunners;
use crate::tenancy::{Organizations, Workspaces};
use crate::worker_tokens::WorkerTokens;

/// The connections of the metadata store's pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolStats {
    /// Open connections, idle or in use.
    pub open: u32,
    /// Idle connections.
    pub idle: usize,
    /// The most connections the pool opens.
    pub max: u32,
}

/// The metadata store: a Postgres connection pool and the repositories
/// over it. Cheap to clone; every clone shares the pool.
#[derive(Clone, Debug)]
pub struct MetaStore {
    pool: PgPool,
}

impl MetaStore {
    /// A store over `pool` (see [`crate::connect`]).
    pub const fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Annotation queues, their rubric and review items.
    pub const fn annotation_queues(&self) -> AnnotationQueues<'_> {
        AnnotationQueues::new(&self.pool)
    }

    /// The connection pool, for the job queue, which shares it.
    pub const fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// The pool's connections: open, idle and the limit.
    pub fn pool_stats(&self) -> PoolStats {
        PoolStats {
            open: self.pool.size(),
            idle: self.pool.num_idle(),
            max: self.pool.options().get_max_connections(),
        }
    }

    /// Checks that Postgres answers.
    pub async fn ping(&self) -> Result<(), MetaError> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    /// Closes the pool, waiting for checked-out connections.
    pub async fn close(&self) {
        self.pool.close().await;
    }

    /// Organizations.
    pub const fn organizations(&self) -> Organizations<'_> {
        Organizations::new(&self.pool)
    }

    /// Workspaces.
    pub const fn workspaces(&self) -> Workspaces<'_> {
        Workspaces::new(&self.pool)
    }

    /// Projects.
    pub const fn projects(&self) -> Projects<'_> {
        Projects::new(&self.pool)
    }

    /// API keys.
    pub const fn api_keys(&self) -> ApiKeys<'_> {
        ApiKeys::new(&self.pool)
    }

    /// BYOK provider credentials and the workspace data keys.
    pub const fn provider_credentials(&self) -> ProviderCredentials<'_> {
        ProviderCredentials::new(&self.pool)
    }

    /// Worker tokens.
    pub const fn worker_tokens(&self) -> WorkerTokens<'_> {
        WorkerTokens::new(&self.pool)
    }

    /// Feedback configs.
    pub const fn feedback_configs(&self) -> FeedbackConfigs<'_> {
        FeedbackConfigs::new(&self.pool)
    }

    /// Model prices.
    pub const fn model_prices(&self) -> ModelPrices<'_> {
        ModelPrices::new(&self.pool)
    }

    /// Datasets, their versions and tags.
    pub const fn datasets(&self) -> Datasets<'_> {
        Datasets::new(&self.pool)
    }

    /// Dataset examples.
    pub const fn examples(&self) -> Examples<'_> {
        Examples::new(&self.pool)
    }

    /// Evaluators and their revisions.
    pub const fn evaluators(&self) -> Evaluators<'_> {
        Evaluators::new(&self.pool)
    }

    /// Evaluator rules.
    pub const fn evaluator_rules(&self) -> EvaluatorRules<'_> {
        EvaluatorRules::new(&self.pool)
    }

    /// The experiments of orrery's runner.
    pub const fn experiment_runners(&self) -> ExperimentRunners<'_> {
        ExperimentRunners::new(&self.pool)
    }
}
