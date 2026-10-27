//! Metadata store.
//!
//! Organizations, workspaces, projects, API keys, datasets, examples,
//! evaluators, rules, annotation queues and provider credentials, stored in
//! Postgres with versioned migrations. The job queue's tables live in the
//! same migration sequence (`orrery-queue` owns the queue logic, not its
//! DDL), so one ordered history describes the whole Postgres schema.

/// The Postgres schema migrations in `crates/orrery-meta/migrations/`,
/// embedded at compile time. Apply them with `MIGRATOR.run(&pool)`.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[cfg(test)]
mod tests {
    use super::MIGRATOR;

    #[test]
    fn migrations_are_embedded_in_order() {
        let versions: Vec<i64> = MIGRATOR.iter().map(|m| m.version).collect();
        assert_eq!(versions, [1, 2, 3, 4]);
        for migration in MIGRATOR.iter() {
            assert!(!migration.sql.as_str().trim().is_empty());
        }
    }
}
