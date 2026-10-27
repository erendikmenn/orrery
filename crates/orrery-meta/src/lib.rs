//! Metadata store.
//!
//! Organizations, workspaces, projects, API keys, datasets, examples,
//! evaluators, rules, annotation queues and provider credentials, stored in
//! Postgres with versioned migrations. The job queue's tables live in the
//! same migration sequence (`orrery-queue` owns the queue logic, not its
//! DDL), so one ordered history describes the whole Postgres schema.

use std::str::FromStr as _;
use std::time::Duration;

use orrery_core::secret::SecretString;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};

/// The Postgres schema migrations in `crates/orrery-meta/migrations/`,
/// embedded at compile time. Apply them with [`migrate`].
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// How to reach Postgres.
#[derive(Clone, Debug)]
pub struct PostgresConfig {
    /// Connection URL (`postgres://user:password@host:port/database`); a
    /// secret because it may hold the password.
    pub url: SecretString,
    /// Pool size.
    pub max_connections: u32,
    /// How long to wait for a free or new connection.
    pub acquire_timeout: Duration,
}

/// Errors of the metadata store.
#[derive(Debug, thiserror::Error)]
pub enum MetaError {
    /// The connection URL does not parse. The URL is not repeated, since it
    /// may hold a password.
    #[error("invalid Postgres connection URL")]
    InvalidUrl,
    /// A database request failed.
    #[error("Postgres error: {0}")]
    Database(#[from] sqlx::Error),
    /// Applying the migrations failed.
    #[error("Postgres migration failed: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
}

/// Opens a connection pool and checks that the database answers.
pub async fn connect(config: &PostgresConfig) -> Result<PgPool, MetaError> {
    let url = config.url.expose();
    if !(url.starts_with("postgres://") || url.starts_with("postgresql://")) {
        return Err(MetaError::InvalidUrl);
    }
    let options = PgConnectOptions::from_str(url).map_err(|_| MetaError::InvalidUrl)?;
    let pool = PgPoolOptions::new()
        .max_connections(config.max_connections)
        .acquire_timeout(config.acquire_timeout)
        .connect_with(options)
        .await?;
    Ok(pool)
}

/// Applies every pending migration of [`MIGRATOR`]. Concurrent callers are
/// serialized by sqlx's advisory lock, so every process of a deployment
/// may call it at startup.
pub async fn migrate(pool: &PgPool) -> Result<(), MetaError> {
    MIGRATOR.run(pool).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_are_embedded_in_order() {
        let versions: Vec<i64> = MIGRATOR.iter().map(|m| m.version).collect();
        assert_eq!(versions, [1, 2, 3, 4, 5]);
        for migration in MIGRATOR.iter() {
            assert!(!migration.sql.as_str().trim().is_empty());
        }
    }

    #[tokio::test]
    async fn invalid_urls_are_reported_without_the_url() {
        for url in [
            "mysql://user:hunter2@host/db",
            "postgres://user:hunter2@host:notaport/db",
        ] {
            let config = PostgresConfig {
                url: SecretString::new(url.to_owned()),
                max_connections: 1,
                acquire_timeout: Duration::from_millis(10),
            };
            let err = connect(&config).await.unwrap_err();
            assert!(matches!(err, MetaError::InvalidUrl), "{err}");
            assert!(!err.to_string().contains("hunter2"));
            assert!(!format!("{config:?}").contains("hunter2"));
        }
    }
}
