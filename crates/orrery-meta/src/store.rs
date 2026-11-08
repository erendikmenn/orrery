//! The metadata store handle.

use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

use crate::annotations::AnnotationQueues;
use crate::api_keys::ApiKeys;
use crate::credentials::ProviderCredentials;
use crate::datasets::Datasets;
use crate::deletions::TraceDeletions;
use crate::error::MetaError;
use crate::evaluators::Evaluators;
use crate::examples::Examples;
use crate::feedback_configs::FeedbackConfigs;
use crate::model_prices::ModelPrices;
use crate::projects::Projects;
use crate::redaction::RedactionPolicies;
use crate::rules::EvaluatorRules;
use crate::runners::ExperimentRunners;
use crate::tenancy::{Organizations, Workspaces};
use crate::worker_tokens::WorkerTokens;

/// Connections for feedback locks: how many feedback writes run at once.
pub const DEFAULT_FEEDBACK_LOCK_CONNECTIONS: u32 = 16;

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

/// The metadata store: Postgres connection pools and the repositories
/// over them. Cheap to clone; every clone shares the pools.
#[derive(Clone, Debug)]
pub struct MetaStore {
    pool: PgPool,
    /// Where feedback writers hold their advisory locks, across trace-store
    /// and archive writes: a store that stalls keeps these connections
    /// busy, never those of the routes, leases and key lookups on `pool`.
    feedback_locks: PgPool,
}

impl MetaStore {
    /// A store over `pool` (see [`crate::connect`]), with the default
    /// number of connections for feedback locks. They are opened on demand,
    /// with the settings of `pool`.
    pub fn new(pool: PgPool) -> Self {
        Self::with_lock_connections(pool, DEFAULT_FEEDBACK_LOCK_CONNECTIONS)
    }

    /// A store over `pool` whose feedback writers hold at most `connections`
    /// connections: more writers wait for one, for as long as `pool`'s
    /// connections are waited for, then fail as unavailable.
    pub fn with_lock_connections(pool: PgPool, connections: u32) -> Self {
        let feedback_locks = PgPoolOptions::new()
            .max_connections(connections)
            .acquire_timeout(pool.options().get_acquire_timeout())
            .idle_timeout(Duration::from_secs(60))
            .connect_lazy_with((*pool.connect_options()).clone());
        Self {
            pool,
            feedback_locks,
        }
    }

    /// The pool feedback writers take their locks on.
    pub(crate) const fn feedback_lock_pool(&self) -> &PgPool {
        &self.feedback_locks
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
        self.feedback_locks.close().await;
        self.pool.close().await;
    }

    /// Deleted traces.
    pub const fn trace_deletions(&self) -> TraceDeletions<'_> {
        TraceDeletions::new(&self.pool)
    }

    /// Deleted traces, on the connections feedback writers hold their
    /// locks on: a writer holding the only `pool` connection in a
    /// transaction can still read the fence.
    pub const fn trace_deletions_for_feedback(&self) -> TraceDeletions<'_> {
        TraceDeletions::new(self.feedback_lock_pool())
    }

    /// The archive scrub's progress.
    pub const fn archive_scrub(&self) -> crate::deletions::ArchiveScrub<'_> {
        crate::deletions::ArchiveScrub::new(&self.pool)
    }

    /// Workspace redaction policies.
    pub const fn redaction_policies(&self) -> RedactionPolicies<'_> {
        RedactionPolicies::new(&self.pool)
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
