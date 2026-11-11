//! Processes that start together on empty stores migrate them once (AC
//! CFG-019, upgrade drill U-11).
//!
//! ClickHouse has no transactions or locks: before the deployment-wide
//! migration lock, two to four `orrery --role all` processes started at the
//! same instant each applied and recorded the ClickHouse migrations, so
//! `orrery_schema_migrations` held a version up to four times (the compat
//! lane's U-11 drill). Postgres was already serialized by sqlx.
//!
//! Runs against the real ClickHouse and Postgres of
//! `deploy/docker-compose.yml` (`just test-integration`), in fresh databases
//! named `orrery_it_<uuid>`.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::str::FromStr as _;
use std::time::Duration;

use orrery_meta::PostgresConfig;
use orrery_storage::ClickHouseConfig;
use sqlx::AssertSqlSafe;
use sqlx::postgres::{PgConnectOptions, PgPool};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use uuid::Uuid;

/// One ClickHouse query over HTTP/1.0 (no chunked answer), its body as text.
async fn ch_query(config: &ClickHouseConfig, database: &str, sql: &str) -> String {
    let url = url::Url::parse(&config.url).unwrap();
    let host = url.host_str().unwrap();
    let mut stream = TcpStream::connect((host, url.port().unwrap()))
        .await
        .unwrap();
    let request = format!(
        "POST /?database={database} HTTP/1.0\r\nHost: {host}\r\nX-ClickHouse-User: {}\r\n\
         X-ClickHouse-Key: {}\r\nContent-Length: {}\r\n\r\n{sql}",
        config.user,
        config.password.expose(),
        sql.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    assert!(
        head.starts_with("HTTP/1.0 200") || head.starts_with("HTTP/1.1 200"),
        "{head}"
    );
    body.trim().to_owned()
}

fn admin_options() -> PgConnectOptions {
    PgConnectOptions::from_str(&orrery_meta::testing::server_url()).unwrap()
}

/// An empty Postgres database and its settings.
async fn empty_postgres() -> (String, PostgresConfig) {
    let name = format!("orrery_it_{}", Uuid::new_v4().simple());
    let admin = PgPool::connect_with(admin_options()).await.unwrap();
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    let url = orrery_meta::testing::server_url();
    let (base, _) = url.rsplit_once('/').unwrap();
    let config = PostgresConfig {
        url: format!("{base}/{name}").into(),
        max_connections: 4,
        acquire_timeout: Duration::from_secs(30),
    };
    (name, config)
}

async fn drop_postgres(name: &str) {
    let admin = PgPool::connect_with(admin_options()).await.unwrap();
    sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {name} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .unwrap();
    admin.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs containers: just test-integration"]
async fn processes_starting_together_record_each_migration_once() {
    for round in 0..5 {
        let (pg_name, postgres) = empty_postgres().await;
        let ch_name = format!("orrery_it_{}", Uuid::new_v4().simple());
        let clickhouse = orrery_storage::testing::config(&ch_name);
        let starts: Vec<_> = (0..4)
            .map(|_| {
                let (clickhouse, postgres) = (clickhouse.clone(), postgres.clone());
                tokio::spawn(
                    async move { orrery_server::migrate_stores(&clickhouse, &postgres).await },
                )
            })
            .collect();
        for start in starts {
            start.await.unwrap().unwrap();
        }

        let counts = ch_query(
            &clickhouse,
            &ch_name,
            "SELECT count(), uniqExact(version) FROM orrery_schema_migrations FORMAT TSV",
        )
        .await;
        let (rows, versions) = counts.split_once('\t').unwrap();
        let (rows, versions): (u64, u64) = (rows.parse().unwrap(), versions.parse().unwrap());
        assert_eq!(
            rows, versions,
            "round {round}: a ClickHouse migration was recorded twice"
        );
        assert_eq!(
            versions,
            u64::try_from(orrery_storage::migrations::MIGRATIONS.len()).unwrap(),
            "round {round}"
        );

        let pool = PgPool::connect_with(admin_options().database(&pg_name))
            .await
            .unwrap();
        let (rows, versions): (i64, i64) =
            sqlx::query_as("SELECT count(*), count(DISTINCT version) FROM _sqlx_migrations")
                .fetch_one(&pool)
                .await
                .unwrap();
        pool.close().await;
        assert_eq!(rows, versions, "round {round}");
        assert_eq!(
            versions,
            i64::try_from(orrery_meta::MIGRATOR.iter().count()).unwrap(),
            "round {round}"
        );

        ch_query(
            &clickhouse,
            "default",
            &format!("DROP DATABASE IF EXISTS {ch_name}"),
        )
        .await;
        drop_postgres(&pg_name).await;
    }
}
