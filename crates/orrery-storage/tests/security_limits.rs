//! LIM-023/033/034 boundaries using the real ClickHouse store.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod common;
use common::{TestDb, at, event, identity, project, scope};
use orrery_core::ids::{RunId, TraceId};
use orrery_core::run::{EventKind, RunFields};
use orrery_core::stats::{StatsInterval, StatsQuery};
use orrery_storage::{Storage, WriteBatch, WriterConfig};
use std::time::Duration;

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim033_trace_count_and_multitrace_boundaries() {
    let db = TestDb::new().await;
    let scope = scope();
    let trace = TraceId::new_v7();
    let events = (0..50000)
        .map(|i| {
            event(
                identity(scope, trace, RunId::new_v7(), at(0)),
                EventKind::Start,
                i,
                at(0),
                RunFields::default(),
            )
        })
        .collect();
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let tree = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
    assert_eq!(tree.run_count, 50000);
    assert_eq!(tree.runs.len(), 50000);
    db.storage
        .write(WriteBatch::of_events(
            scope,
            vec![event(
                identity(scope, trace, RunId::new_v7(), at(1)),
                EventKind::Start,
                50000,
                at(1),
                RunFields::default(),
            )],
        ))
        .await
        .unwrap();
    let tree = db.storage.get_trace(&scope, trace).await.unwrap().unwrap();
    assert_eq!(tree.run_count, 50001);
    assert_eq!(tree.runs.len(), 50000);
    let ids: Vec<_> = (0..1001).map(|_| TraceId::new_v7()).collect();
    assert!(
        db.storage
            .get_traces(&scope, &ids[..1000])
            .await
            .unwrap()
            .is_empty()
    );
    assert!(db.storage.get_traces(&scope, &ids).await.is_err());
    assert_eq!(db.count("run_events", &[]).await, 50001);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim034_exact_percentile_boundary_and_deterministic_overflow() {
    let db = TestDb::new().await;
    let scope = scope();
    let events = (0..8192_u64)
        .map(|i| {
            let end = at(0).saturating_add_micros(i64::try_from(i + 1).unwrap() * 1000);
            event(
                identity(scope, TraceId::new_v7(), RunId::new_v7(), at(0)),
                EventKind::End,
                i,
                end,
                RunFields {
                    end_time: Some(end),
                    ..RunFields::default()
                },
            )
        })
        .collect();
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let query = StatsQuery {
        from: at(0),
        to: at(3600),
        interval: StatsInterval::OneHour,
        root_only: true,
    };
    let stats = db
        .storage
        .project_stats(&scope, project(), &query)
        .await
        .unwrap();
    assert_eq!(stats.totals.run_count, 8192);
    assert_eq!(stats.totals.latency_p50_ms, Some(4096.5));
    let end = at(0).saturating_add_micros(8_193_000);
    db.storage
        .write(WriteBatch::of_events(
            scope,
            vec![event(
                identity(scope, TraceId::new_v7(), RunId::new_v7(), at(0)),
                EventKind::End,
                8193,
                end,
                RunFields {
                    end_time: Some(end),
                    ..RunFields::default()
                },
            )],
        ))
        .await
        .unwrap();
    let first = db
        .storage
        .project_stats(&scope, project(), &query)
        .await
        .unwrap();
    assert_eq!(first.totals.run_count, 8193);
    for _ in 0..3 {
        let next = db
            .storage
            .project_stats(&scope, project(), &query)
            .await
            .unwrap();
        assert_eq!(next.totals, first.totals);
        assert_eq!(next.buckets, first.buckets);
    }
    assert_eq!(db.count("run_events", &[]).await, 8193);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim023_row_flush_default_and_lowered_retains_overflow() {
    for rows in [100_000, 16] {
        let db = TestDb::with_writer(WriterConfig {
            max_batch_rows: rows,
            ..WriterConfig::default()
        })
        .await;
        let scope = scope();
        for count in [rows, rows + 1] {
            let events = (0..count)
                .map(|i| {
                    event(
                        identity(scope, TraceId::new_v7(), RunId::new_v7(), at(0)),
                        EventKind::Start,
                        i as u64,
                        at(0),
                        RunFields::default(),
                    )
                })
                .collect();
            db.storage
                .write(WriteBatch::of_events(scope, events))
                .await
                .unwrap();
        }
        assert_eq!(db.count("run_events", &[]).await, (2 * rows + 1) as u64);
        db.drop().await;
    }
}

#[test]
fn lim023_048_default_writer_and_read_budgets() {
    let config = WriterConfig::default();
    assert_eq!(config.max_batch_rows, 100_000);
    assert_eq!(config.max_batch_bytes, 8 << 20);
    assert_eq!(config.buffer_bytes, 256 << 20);
    assert_eq!(config.max_concurrent_inserts, 8);
    assert_eq!(config.flush_interval, Duration::from_millis(250));
    assert_eq!(config.write_deadline, Duration::from_secs(30));
    let reads = orrery_storage::ReadLimits::default();
    assert_eq!(reads.heavy_concurrency, 4);
    assert_eq!(reads.heavy_queue, 64);
    assert_eq!(reads.heavy_threads, 0);
    assert_eq!(reads.heavy_priority, 8);
    assert_eq!(reads.max_query_memory, 4 << 30);
}

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim048_heavy_query_concurrency_default_and_lowered() {
    use orrery_storage::ClickHouseStorage;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::net::{TcpListener, TcpStream};
    for capacity in [4, 2] {
        let db = TestDb::new().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay_url = format!("http://{}", listener.local_addr().unwrap());
        let mut config = common::config(&db.name);
        let address = config
            .url
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .to_owned();
        config.url = relay_url;
        config.reads.heavy_concurrency = capacity;
        let accepted = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let relay = tokio::spawn({
            let accepted = Arc::clone(&accepted);
            let gate = Arc::clone(&gate);
            async move {
                let mut copies = tokio::task::JoinSet::new();
                loop {
                    let (mut downstream, _) = listener.accept().await.unwrap();
                    accepted.fetch_add(1, Ordering::SeqCst);
                    let address = address.clone();
                    let gate = Arc::clone(&gate);
                    copies.spawn(async move {
                        // Delay the real ClickHouse TCP stream; never synthesize database answers.
                        let permit = gate.acquire().await.unwrap();
                        permit.forget();
                        let mut upstream = TcpStream::connect(address).await.unwrap();
                        let _ = tokio::io::copy_bidirectional(&mut downstream, &mut upstream).await;
                    });
                }
            }
        });
        let store = ClickHouseStorage::new(config).unwrap();
        let scope = scope();
        let mut reads = vec![];
        for _ in 0..=capacity {
            let store = store.clone();
            reads.push(tokio::spawn(async move {
                store
                    .project_stats(
                        &scope,
                        project(),
                        &StatsQuery {
                            from: at(0),
                            to: at(3600),
                            interval: StatsInterval::OneHour,
                            root_only: true,
                        },
                    )
                    .await
            }));
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while accepted.load(Ordering::SeqCst) < capacity {
            assert!(std::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(accepted.load(Ordering::SeqCst), capacity);
        gate.add_permits(capacity + 1);
        for read in reads {
            assert_eq!(read.await.unwrap().unwrap().totals.run_count, 0);
        }
        assert_eq!(db.count("run_events", &[]).await, 0);
        store.shutdown().await;
        relay.abort();
        let _ = relay.await;
        db.drop().await;
    }
}

#[tokio::test]
#[ignore = "needs isolated containers and 256 MiB allocation: just security limits"]
async fn lim023_default_and_lowered_buffer_exact_accounting() {
    use orrery_core::run::Payload;
    use orrery_storage::StorageError;
    for capacity in [256 * 1024 * 1024, 64 * 1024] {
        let db = TestDb::with_writer(WriterConfig {
            buffer_bytes: capacity,
            max_batch_bytes: 1024 * 1024 * 1024,
            flush_interval: Duration::from_secs(600),
            ..WriterConfig::default()
        })
        .await;
        let scope = scope();
        let batch = |bytes: usize| {
            // Writer accounting: 256 fixed event bytes plus inline payload bytes.
            let fields = RunFields {
                inputs: Some(Payload::inline(format!("\"{}\"", "a".repeat(bytes - 258)))),
                ..RunFields::default()
            };
            WriteBatch::of_events(
                scope,
                vec![event(
                    identity(scope, TraceId::new_v7(), RunId::new_v7(), at(0)),
                    EventKind::Start,
                    1,
                    at(0),
                    fields,
                )],
            )
        };
        assert!(matches!(
            db.storage.try_write(batch(capacity + 1)).await,
            Err(StorageError::TooLarge { .. })
        ));
        assert_eq!(db.count("run_events", &[]).await, 0);
        let storage = db.storage.clone();
        let exact = batch(capacity);
        let pending = tokio::spawn(async move { storage.try_write(exact).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!pending.is_finished());
        assert!(matches!(
            db.storage.try_write(batch(258)).await,
            Err(StorageError::Overloaded)
        ));
        assert_eq!(db.count("run_events", &[]).await, 0);
        db.storage.shutdown().await;
        pending.await.unwrap().unwrap();
        assert_eq!(db.count("run_events", &[]).await, 1);
        let size: u64 = db
            .raw
            .query_raw("SELECT assumeNotNull(length(inputs)) FROM run_events")
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(size, (capacity - 256) as u64);
        db.drop().await;
    }
}

#[tokio::test]
#[ignore = "needs isolated containers and default 30s deadline: just security limits"]
async fn lim023_write_deadline_prevents_a_stalled_transport_from_writing() {
    use orrery_storage::ClickHouseStorage;
    use tokio::net::TcpListener;
    for deadline in [Duration::from_secs(30), Duration::from_millis(50)] {
        let db = TestDb::new().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay_url = format!("http://{}", listener.local_addr().unwrap());
        // Hold connections before forwarding any bytes to the real database.
        let relay = tokio::spawn(async move {
            let mut held = vec![];
            loop {
                held.push(listener.accept().await.unwrap().0);
            }
        });
        let mut config = common::config(&db.name);
        config.url = relay_url;
        config.writer = WriterConfig {
            write_deadline: deadline,
            ..WriterConfig::default()
        };
        let storage = ClickHouseStorage::new(config).unwrap();
        let scope = scope();
        let mut batch = WriteBatch::of_events(
            scope,
            vec![event(
                identity(scope, TraceId::new_v7(), RunId::new_v7(), at(0)),
                EventKind::Start,
                1,
                at(0),
                RunFields::default(),
            )],
        );
        batch.urgent = true;
        let began = std::time::Instant::now();
        assert!(storage.write(batch).await.is_err());
        assert!(began.elapsed() >= deadline);
        assert!(began.elapsed() < deadline + Duration::from_secs(3));
        assert_eq!(db.count("run_events", &[]).await, 0);
        storage.shutdown().await;
        relay.abort();
        let _ = relay.await;
        db.drop().await;
    }
}

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
#[allow(clippy::too_many_lines)] // One relay lifetime, from schema warmup through cleanup.
async fn lim023_insert_concurrency_default_and_lowered() {
    use orrery_storage::ClickHouseStorage;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::net::{TcpListener, TcpStream};
    for capacity in [8, 2] {
        let db = TestDb::new().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay_url = format!("http://{}", listener.local_addr().unwrap());
        let mut config = common::config(&db.name);
        let address = config
            .url
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .to_owned();
        config.url = relay_url;
        config.writer = WriterConfig {
            max_concurrent_inserts: capacity,
            max_batch_rows: 1,
            ..WriterConfig::default()
        };
        let accepted = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let (reset, mut resets) = tokio::sync::mpsc::channel::<tokio::sync::oneshot::Sender<()>>(1);
        let relay = tokio::spawn({
            let accepted = Arc::clone(&accepted);
            let gate = Arc::clone(&gate);
            async move {
                let mut copies = tokio::task::JoinSet::new();
                loop {
                    let (mut downstream, _) = tokio::select! {
                        accepted = listener.accept() => accepted.unwrap(),
                        Some(ack) = resets.recv() => {
                            copies.abort_all();
                            while copies.join_next().await.is_some() {}
                            accepted.store(0, Ordering::SeqCst);
                            let _ = ack.send(());
                            continue;
                        }
                    };
                    accepted.fetch_add(1, Ordering::SeqCst);
                    let address = address.clone();
                    let gate = Arc::clone(&gate);
                    copies.spawn(async move {
                        gate.acquire().await.unwrap().forget();
                        let mut upstream = TcpStream::connect(address).await.unwrap();
                        let _ = tokio::io::copy_bidirectional(&mut downstream, &mut upstream).await;
                    });
                }
            }
        });
        let storage = ClickHouseStorage::new(config).unwrap();
        let scope = scope();
        // Warm the client's serialized table-schema lookup on the real store,
        // then close its idle connection before counting concurrent inserts.
        gate.add_permits(1);
        storage
            .write(WriteBatch::of_events(
                scope,
                vec![event(
                    identity(scope, TraceId::new_v7(), RunId::new_v7(), at(0)),
                    EventKind::Start,
                    1,
                    at(0),
                    RunFields::default(),
                )],
            ))
            .await
            .unwrap();
        let (ack, done) = tokio::sync::oneshot::channel();
        reset.send(ack).await.unwrap();
        done.await.unwrap();
        let mut writes = vec![];
        for _ in 0..=capacity {
            let storage = storage.clone();
            writes.push(tokio::spawn(async move {
                storage
                    .write(WriteBatch::of_events(
                        scope,
                        vec![event(
                            identity(scope, TraceId::new_v7(), RunId::new_v7(), at(0)),
                            EventKind::Start,
                            1,
                            at(0),
                            RunFields::default(),
                        )],
                    ))
                    .await
            }));
        }
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while accepted.load(Ordering::SeqCst) < capacity {
            assert!(
                std::time::Instant::now() < end,
                "expected {capacity} inserts, observed {} connections; completed writes {}",
                accepted.load(Ordering::SeqCst),
                writes.iter().filter(|write| write.is_finished()).count()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(accepted.load(Ordering::SeqCst), capacity);
        assert_eq!(db.count("run_events", &[]).await, 1);
        gate.add_permits(capacity + 1);
        for write in writes {
            write.await.unwrap().unwrap();
        }
        assert_eq!(db.count("run_events", &[]).await, (capacity + 2) as u64);
        storage.shutdown().await;
        relay.abort();
        let _ = relay.await;
        db.drop().await;
    }
}

#[tokio::test]
#[ignore = "needs isolated containers: just security limits"]
async fn lim023_byte_group_and_flush_clock_default_and_lowered() {
    use orrery_core::run::Payload;
    for threshold in [8 * 1024 * 1024, 64 * 1024] {
        for bytes in [threshold - 1, threshold, threshold + 1] {
            let db = TestDb::with_writer(WriterConfig {
                max_batch_bytes: threshold,
                flush_interval: Duration::from_secs(600),
                ..WriterConfig::default()
            })
            .await;
            let scope = scope();
            let row = event(
                identity(scope, TraceId::new_v7(), RunId::new_v7(), at(0)),
                EventKind::Start,
                1,
                at(0),
                RunFields {
                    inputs: Some(Payload::inline(format!("\"{}\"", "a".repeat(bytes - 258)))),
                    ..RunFields::default()
                },
            );
            let storage = db.storage.clone();
            let pending = tokio::spawn(async move {
                storage.write(WriteBatch::of_events(scope, vec![row])).await
            });
            if bytes < threshold {
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert!(!pending.is_finished());
                assert_eq!(db.count("run_events", &[]).await, 0);
                db.storage.shutdown().await;
            }
            tokio::time::timeout(Duration::from_secs(5), pending)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(db.count("run_events", &[]).await, 1);
            db.drop().await;
        }
    }
    for interval in [Duration::from_millis(250), Duration::from_millis(20)] {
        let db = TestDb::with_writer(WriterConfig {
            flush_interval: interval,
            ..WriterConfig::default()
        })
        .await;
        let scope = scope();
        let row = event(
            identity(scope, TraceId::new_v7(), RunId::new_v7(), at(0)),
            EventKind::Start,
            1,
            at(0),
            RunFields::default(),
        );
        let began = std::time::Instant::now();
        db.storage
            .write(WriteBatch::of_events(scope, vec![row]))
            .await
            .unwrap();
        assert!(began.elapsed() >= interval);
        assert!(began.elapsed() < interval + Duration::from_secs(3));
        assert_eq!(db.count("run_events", &[]).await, 1);
        db.drop().await;
    }
}
