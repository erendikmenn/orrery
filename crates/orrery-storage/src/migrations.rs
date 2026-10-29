//! ClickHouse schema migrations.
//!
//! Migrations are numbered SQL files in `crates/orrery-storage/migrations/`,
//! embedded at compile time and listed in [`MIGRATIONS`]. A file may contain
//! several statements separated by `;`. [`migrate`] applies, in order, every
//! migration that the target database has not recorded yet, and records each
//! one in the `orrery_schema_migrations` table after all of its statements
//! succeeded.
//!
//! ClickHouse has no transactional DDL, so a migration that fails halfway is
//! not rolled back. Every statement must therefore be idempotent
//! (`CREATE ... IF NOT EXISTS`, `CREATE OR REPLACE VIEW`, `ALTER TABLE ...
//! ADD COLUMN IF NOT EXISTS`, `ALTER TABLE ... MATERIALIZE COLUMN`, `DROP
//! TABLE IF EXISTS`, and the copies of [`IDEMPOTENT_COPIES`]), so that
//! re-running a failed migration completes it. An applied migration must never be edited: [`migrate`]
//! refuses to run when the checksum of an applied migration changed.

use clickhouse::Client;
use serde::Deserialize;

/// One numbered schema migration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Migration {
    /// Version number, equal to the numeric prefix of the file name.
    pub version: u32,
    /// Name, equal to the file name without the prefix and extension.
    pub name: &'static str,
    /// The SQL text of the migration file.
    pub sql: &'static str,
}

impl Migration {
    /// The statements of this migration, in order, without comments.
    pub fn statements(&self) -> Vec<String> {
        split_statements(self.sql)
    }

    /// A stable checksum of the migration's SQL text.
    pub fn checksum(&self) -> String {
        checksum(self.sql)
    }
}

macro_rules! migration {
    ($version:literal, $name:literal, $file:literal) => {
        Migration {
            version: $version,
            name: $name,
            sql: include_str!(concat!("../migrations/", $file)),
        }
    };
}

/// Every ClickHouse migration, in version order.
pub static MIGRATIONS: &[Migration] = &[
    migration!(1, "run_events", "0001_run_events.sql"),
    migration!(2, "runs", "0002_runs.sql"),
    migration!(3, "trace_runs", "0003_trace_runs.sql"),
    migration!(4, "feedback", "0004_feedback.sql"),
    migration!(5, "run_attachments", "0005_run_attachments.sql"),
    migration!(6, "traces_runs", "0006_traces_runs.sql"),
    migration!(7, "run_flags", "0007_run_flags.sql"),
    migration!(8, "feedback_v2", "0008_feedback_v2.sql"),
    migration!(9, "drop_feedback", "0009_drop_feedback.sql"),
    migration!(10, "runs_changed_in", "0010_runs_changed_in.sql"),
];

/// Statements that copy rows into a `ReplacingMergeTree` table: running
/// one again writes rows with the same sort key and version, which
/// collapse, so they are idempotent although they are inserts. Each is
/// listed by its first line.
pub const IDEMPOTENT_COPIES: &[&str] = &["INSERT INTO feedback_v2"];

/// The table that records applied migrations, created by [`migrate`].
pub const MIGRATIONS_TABLE: &str = "orrery_schema_migrations";

const CREATE_MIGRATIONS_TABLE: &str = "CREATE TABLE IF NOT EXISTS orrery_schema_migrations
(
    version UInt32,
    name String,
    checksum String,
    applied_at DateTime64(3, 'UTC') DEFAULT now64(3)
)
ENGINE = ReplacingMergeTree
ORDER BY version";

/// Errors returned by the migration runner.
#[derive(Debug, thiserror::Error)]
pub enum MigrationError {
    /// A ClickHouse request failed.
    #[error("ClickHouse error while migrating: {0}")]
    ClickHouse(#[from] clickhouse::error::Error),
    /// A statement of a migration failed.
    #[error("migration {version} ({name}) failed at statement {statement}: {source}")]
    Statement {
        /// Version of the failing migration.
        version: u32,
        /// Name of the failing migration.
        name: &'static str,
        /// One-based index of the failing statement within the migration.
        statement: usize,
        /// The underlying ClickHouse error.
        source: clickhouse::error::Error,
    },
    /// An applied migration's SQL changed after it was applied.
    #[error(
        "migration {version} ({name}) was applied with checksum {applied} but the embedded SQL has checksum {embedded}; applied migrations must not be edited"
    )]
    ChecksumMismatch {
        /// Version of the changed migration.
        version: u32,
        /// Name of the changed migration.
        name: &'static str,
        /// Checksum recorded in the database.
        applied: String,
        /// Checksum of the embedded SQL.
        embedded: String,
    },
    /// The database records a migration this binary does not know.
    #[error(
        "the database records migration {0}, which this binary does not know; refusing to run against a newer schema"
    )]
    UnknownVersion(u32),
    /// A database name contains characters other than ASCII letters, digits
    /// and underscores.
    #[error("invalid ClickHouse database name {0:?}")]
    InvalidDatabaseName(String),
}

/// What [`migrate`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MigrationReport {
    /// Versions applied by this call, in order.
    pub applied: Vec<u32>,
    /// Versions that were already applied before this call.
    pub already_applied: Vec<u32>,
}

#[derive(clickhouse::Row, Deserialize)]
struct AppliedMigration {
    version: u32,
    checksum: String,
}

/// Creates `database` if it does not exist.
///
/// `client` must point at a database that already exists (for example
/// `default`); the new database is not selected on it.
pub async fn create_database(client: &Client, database: &str) -> Result<(), MigrationError> {
    validate_database_name(database)?;
    client
        .query_raw(&format!("CREATE DATABASE IF NOT EXISTS {database}"))
        .execute()
        .await?;
    Ok(())
}

/// Applies every pending migration in [`MIGRATIONS`] to the database selected
/// on `client` (see [`Client::with_database`]).
pub async fn migrate(client: &Client) -> Result<MigrationReport, MigrationError> {
    client.query_raw(CREATE_MIGRATIONS_TABLE).execute().await?;
    let applied: Vec<AppliedMigration> = client
        .query_raw(
            "SELECT version, argMax(checksum, applied_at) AS checksum \
             FROM orrery_schema_migrations GROUP BY version ORDER BY version",
        )
        .fetch_all()
        .await?;

    let mut report = MigrationReport::default();
    for row in &applied {
        let Some(migration) = MIGRATIONS.iter().find(|m| m.version == row.version) else {
            return Err(MigrationError::UnknownVersion(row.version));
        };
        let embedded = migration.checksum();
        if embedded != row.checksum {
            return Err(MigrationError::ChecksumMismatch {
                version: migration.version,
                name: migration.name,
                applied: row.checksum.clone(),
                embedded,
            });
        }
        report.already_applied.push(migration.version);
    }

    for migration in MIGRATIONS {
        if report.already_applied.contains(&migration.version) {
            continue;
        }
        for (index, statement) in migration.statements().iter().enumerate() {
            client
                .query_raw(statement)
                .execute()
                .await
                .map_err(|source| MigrationError::Statement {
                    version: migration.version,
                    name: migration.name,
                    statement: index + 1,
                    source,
                })?;
        }
        client
            .query_raw(
                "INSERT INTO orrery_schema_migrations (version, name, checksum) \
                 VALUES ({version:UInt32}, {name:String}, {checksum:String})",
            )
            .param("version", migration.version)
            .param("name", migration.name)
            .param("checksum", migration.checksum())
            .execute()
            .await?;
        report.applied.push(migration.version);
    }
    Ok(report)
}

/// Checks that `name` is a database name orrery accepts: 1 to 128 ASCII
/// letters, digits and underscores, not starting with a digit (so it can be
/// used in DDL without quoting).
pub fn validate_database_name(name: &str) -> Result<(), MigrationError> {
    let valid = !name.is_empty()
        && name.len() <= 128
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if valid {
        Ok(())
    } else {
        Err(MigrationError::InvalidDatabaseName(name.to_owned()))
    }
}

/// Splits SQL text into statements on `;`, dropping `--` and `/* */`
/// comments and empty statements. Semicolons and comment markers inside
/// single-quoted strings, double-quoted and backquoted identifiers are kept.
pub fn split_statements(sql: &str) -> Vec<String> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Normal,
        Quoted(char),
        LineComment,
        BlockComment,
    }

    let mut statements = Vec::new();
    let mut current = String::new();
    let mut state = State::Normal;
    let mut chars = sql.chars().peekable();

    while let Some(c) = chars.next() {
        match state {
            State::Normal => match c {
                '-' if chars.peek() == Some(&'-') => {
                    chars.next();
                    state = State::LineComment;
                }
                '/' if chars.peek() == Some(&'*') => {
                    chars.next();
                    state = State::BlockComment;
                }
                ';' => push_statement(&mut statements, &mut current),
                '\'' | '"' | '`' => {
                    current.push(c);
                    state = State::Quoted(c);
                }
                _ => current.push(c),
            },
            State::Quoted(quote) => {
                current.push(c);
                if c == '\\' {
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                    }
                } else if c == quote {
                    if chars.peek() == Some(&quote) {
                        // A doubled quote is an escaped quote.
                        current.extend(chars.next());
                    } else {
                        state = State::Normal;
                    }
                }
            }
            State::LineComment => {
                if c == '\n' {
                    current.push('\n');
                    state = State::Normal;
                }
            }
            State::BlockComment => {
                if c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    current.push(' ');
                    state = State::Normal;
                }
            }
        }
    }
    push_statement(&mut statements, &mut current);
    statements
}

fn push_statement(statements: &mut Vec<String>, current: &mut String) {
    let statement = current
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if !statement.is_empty() {
        statements.push(statement);
    }
    current.clear();
}

/// A stable checksum of SQL text: 64-bit FNV-1a, as 16 lowercase hex digits.
///
/// Stable across Rust versions and platforms (unlike the standard library's
/// hashers), so it can be stored in the database.
pub fn checksum(sql: &str) -> String {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let hash = sql.bytes().fold(OFFSET_BASIS, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(PRIME)
    });
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn splits_on_semicolons_and_drops_comments() {
        let sql =
            "-- leading comment\nCREATE TABLE a (x UInt8); /* block */\n\nSELECT 1;\n-- trailing\n";
        assert_eq!(
            split_statements(sql),
            vec!["CREATE TABLE a (x UInt8)", "SELECT 1"]
        );
    }

    #[test]
    fn keeps_semicolons_and_comment_markers_inside_quotes() {
        let sql = "SELECT 'a;b', 'it''s -- not a comment', \"col;\", `x/*y*/`, 'esc\\';x';";
        assert_eq!(
            split_statements(sql),
            vec!["SELECT 'a;b', 'it''s -- not a comment', \"col;\", `x/*y*/`, 'esc\\';x'"]
        );
    }

    #[test]
    fn last_statement_needs_no_semicolon() {
        assert_eq!(
            split_statements("SELECT 1;\nSELECT 2"),
            vec!["SELECT 1", "SELECT 2"]
        );
        assert!(split_statements("-- only a comment\n").is_empty());
    }

    #[test]
    fn checksum_is_stable() {
        assert_eq!(checksum(""), "cbf29ce484222325");
        assert_eq!(checksum("a"), "af63dc4c8601ec8c");
        assert_ne!(checksum("SELECT 1"), checksum("SELECT 2"));
    }

    #[test]
    fn migrations_match_the_files_on_disk() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let mut files: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| Path::new(name).extension().is_some_and(|ext| ext == "sql"))
            .collect();
        files.sort();
        let listed: Vec<String> = MIGRATIONS
            .iter()
            .map(|m| format!("{:04}_{}.sql", m.version, m.name))
            .collect();
        assert_eq!(
            files, listed,
            "every migration file must be listed in MIGRATIONS, in order"
        );
        for (index, migration) in MIGRATIONS.iter().enumerate() {
            assert_eq!(
                migration.version as usize,
                index + 1,
                "versions must be consecutive"
            );
            let on_disk = std::fs::read_to_string(dir.join(&listed[index])).unwrap();
            assert_eq!(on_disk, migration.sql);
            assert!(
                !migration.statements().is_empty(),
                "migration {} is empty",
                migration.version
            );
        }
    }

    #[test]
    fn migration_statements_are_idempotent() {
        for migration in MIGRATIONS {
            for statement in migration.statements() {
                let alter = statement.starts_with("ALTER TABLE ")
                    && (statement.contains(" ADD COLUMN IF NOT EXISTS ")
                        || statement.contains(" MATERIALIZE COLUMN "));
                let first_line = statement.lines().next().unwrap_or_default();
                assert!(
                    statement.starts_with("CREATE TABLE IF NOT EXISTS ")
                        || statement.starts_with("CREATE VIEW IF NOT EXISTS ")
                        || statement.starts_with("CREATE OR REPLACE VIEW ")
                        || statement.starts_with("CREATE MATERIALIZED VIEW IF NOT EXISTS ")
                        || statement.starts_with("DROP TABLE IF EXISTS ")
                        || IDEMPOTENT_COPIES.contains(&first_line)
                        || alter,
                    "migration {} has a statement that is not idempotent: {}",
                    migration.version,
                    statement.lines().next().unwrap_or_default()
                );
            }
        }
    }

    #[test]
    fn database_names_are_validated() {
        assert!(validate_database_name("orrery_it_0a1b").is_ok());
        for bad in ["", "1abc", "a-b", "a;DROP", "a b"] {
            assert!(validate_database_name(bad).is_err(), "{bad:?}");
        }
    }
}
