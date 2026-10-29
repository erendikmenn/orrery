//! Conformance of run reads with the reference merge of `orrery-core`:
//! events written through the group-commit writer, in adversarial orders
//! and as separate parts, must read back exactly as `MergedRun::merge`
//! computes them. Runs against the real ClickHouse from
//! `deploy/docker-compose.yml` (`just test-integration`).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// Scenario tests name their runs a, b, c... and read best as one block.
#![allow(clippy::many_single_char_names, clippy::too_many_lines)]

mod common;

use std::collections::{BTreeMap, HashMap};

use common::{TestDb, at, event, identity, project, root, scope};
use orrery_core::ids::{ExampleId, ProjectId, RunId, TraceId, WorkspaceId, WorkspaceScope};
use orrery_core::rollup::{Rollup, UsageNode, rollups};
use orrery_core::run::{
    Attachment, BlobPointer, EventKind, MergedRun, Payload, RunAttachment, RunEvent, RunFields,
    RunIdentity, RunStatus, RunType,
};
use orrery_core::time::Timestamp;
use orrery_core::usage::{CostUsage, TokenUsage, Usd};
use orrery_storage::{RunKey, Storage, WriteBatch};
use uuid::Uuid;

/// Writes each event on its own (one part per event, merged on read).
async fn write_each(db: &TestDb, scope: WorkspaceScope, events: &[RunEvent]) {
    for event in events {
        db.storage
            .write(WriteBatch::of_events(scope, vec![event.clone()]))
            .await
            .unwrap();
    }
}

/// The reference rollups (`orrery_core::rollup`) of the runs of `events`:
/// each run's own usage merged over its events whatever their project or
/// start time (as the store does), summed per trace.
fn reference_rollups(events: &[RunEvent]) -> HashMap<(TraceId, RunId), Rollup> {
    let unified: Vec<RunEvent> = events
        .iter()
        .map(|event| {
            let mut event = event.clone();
            event.identity.project_id = ProjectId::from_uuid(Uuid::nil());
            event.identity.start_time = at(0);
            event
        })
        .collect();
    let mut by_trace: HashMap<TraceId, Vec<UsageNode>> = HashMap::new();
    for run in MergedRun::merge(&unified) {
        let detail = run.detail();
        by_trace
            .entry(run.identity.trace_id)
            .or_default()
            .push(UsageNode {
                run_id: run.identity.run_id,
                parent_run_id: detail.summary.parent_run_id,
                dotted_order: detail.summary.dotted_order.clone(),
                run_type: detail.summary.run_type.map(|t| t.as_str().to_owned()),
                tokens: detail.summary.tokens,
                cost: detail.summary.cost,
            });
    }
    by_trace
        .into_iter()
        .flat_map(|(trace, nodes)| {
            rollups(&nodes)
                .into_iter()
                .map(move |(run, rollup)| ((trace, run), rollup))
        })
        .collect()
}

/// Asserts that every run of `events` reads back as the reference merge,
/// with its usage rolled up as the reference rollup sums it, one at a time
/// and all at once.
async fn assert_reference(db: &TestDb, scope: WorkspaceScope, events: &[RunEvent], label: &str) {
    let merged = MergedRun::merge(events);
    let rolled = reference_rollups(events);
    let keys: Vec<RunKey> = merged
        .iter()
        .map(|run| RunKey {
            trace_id: run.identity.trace_id,
            run_id: run.identity.run_id,
        })
        .collect();
    let mut together: BTreeMap<RunId, _> = db
        .storage
        .get_runs(&scope, &keys)
        .await
        .unwrap()
        .into_iter()
        .map(|detail| (detail.summary.id, detail))
        .collect();
    assert_eq!(together.len(), merged.len(), "{label}: get_runs");
    for expected in merged {
        let id = expected.identity;
        let stored = db
            .storage
            .get_run(&scope, id.run_id, Some(id.trace_id))
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("{label}: run {} missing", id.run_id));
        let mut expected = expected.detail();
        // No feedback in these tests: empty stats.
        expected.summary.feedback_stats = Some(BTreeMap::new());
        let rollup = rolled
            .get(&(id.trace_id, id.run_id))
            .copied()
            .unwrap_or_default();
        expected.summary.tokens = rollup.tokens;
        expected.summary.cost = rollup.cost;
        assert_eq!(stored, expected, "{label}: run {}", id.run_id);
        assert_eq!(
            together.remove(&id.run_id),
            Some(expected),
            "{label}: get_runs of {}",
            id.run_id
        );
    }
}

fn fields() -> RunFields {
    RunFields::default()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn adversarial_orders_read_like_the_reference() {
    let db = TestDb::new().await;
    let scope = scope();
    let run = |start: i64| {
        let (trace, run) = root();
        identity(scope, trace, run, at(start))
    };

    // End before start: the end's fields show at once, the start's later.
    let a = run(0);
    let a_end = event(
        a,
        EventKind::End,
        2,
        at(5),
        RunFields {
            end_time: Some(at(4)),
            outputs: Some(Payload::inline(r#"{"answer":42}"#)),
            name: Some("from end".into()),
            ..fields()
        },
    );
    let a_start = event(
        a,
        EventKind::Start,
        1,
        at(6),
        RunFields {
            name: Some("from start".into()),
            inputs: Some(Payload::inline(r#"{"question":"?"}"#)),
            run_type: Some(RunType::new("llm")),
            ..fields()
        },
    );
    write_each(&db, scope, std::slice::from_ref(&a_end)).await;
    let only_end = db
        .storage
        .get_run(&scope, a.run_id, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(only_end.summary.status, RunStatus::Success);
    assert_eq!(only_end.summary.name.as_deref(), Some("from end"));
    assert!(!only_end.has_start);
    write_each(&db, scope, std::slice::from_ref(&a_start)).await;
    let done = db
        .storage
        .get_run(&scope, a.run_id, None)
        .await
        .unwrap()
        .unwrap();
    // The end wins the name: its event time (the end time) is later.
    assert_eq!(done.summary.name.as_deref(), Some("from end"));
    assert_eq!(done.inputs.as_ref().unwrap().text, r#"{"question":"?"}"#);
    assert!(done.has_start);

    // Duplicates and retries: same values, more events.
    let b = run(10);
    let b_start = event(
        b,
        EventKind::Start,
        3,
        at(10),
        RunFields {
            name: Some("b".into()),
            ..fields()
        },
    );
    let mut b_retry = b_start.clone();
    b_retry.request_id = orrery_core::ids::RequestId::new_v7();
    b_retry.event_id = orrery_core::ids::EventId::derive(b_retry.request_id, 0);
    b_retry.seq = 4;

    // Update after end applies; nulls never overwrite; empty values do.
    let c = run(20);
    let c_start = event(
        c,
        EventKind::Start,
        5,
        at(20),
        RunFields {
            name: Some("c".into()),
            // A model run, so its usage reads back as its own.
            run_type: Some(RunType::new("llm")),
            tags: Some(vec!["x".into(), "y".into()]),
            metadata: Some(BTreeMap::from([("k".into(), "v".into())])),
            ..fields()
        },
    );
    let c_end = event(
        c,
        EventKind::End,
        6,
        at(21),
        RunFields {
            end_time: Some(at(21)),
            ..fields()
        },
    );
    let c_update = event(
        c,
        EventKind::Update,
        7,
        at(30),
        RunFields {
            tags: Some(Vec::new()),
            tokens: TokenUsage {
                total_tokens: Some(9),
                ..TokenUsage::default()
            },
            ..fields()
        },
    );
    // A later end-time correction wins, an earlier one loses.
    let c_later_end = event(
        c,
        EventKind::End,
        8,
        at(31),
        RunFields {
            end_time: Some(at(25)),
            ..fields()
        },
    );
    let c_earlier_end = event(
        c,
        EventKind::End,
        9,
        at(32),
        RunFields {
            end_time: Some(at(22)),
            ..fields()
        },
    );

    // A heartbeat after the end never replaces final values.
    let d = run(40);
    let d_end = event(
        d,
        EventKind::End,
        10,
        at(41),
        RunFields {
            end_time: Some(at(41)),
            outputs: Some(Payload::inline(r#"{"final":true}"#)),
            ..fields()
        },
    );
    let d_beat = event(
        d,
        EventKind::Heartbeat,
        11,
        at(50),
        RunFields {
            outputs: Some(Payload::inline(r#"{"partial":true}"#)),
            ..fields()
        },
    );

    // An error after a successful end makes the status error.
    let e = run(60);
    let e_end = event(
        e,
        EventKind::End,
        12,
        at(61),
        RunFields {
            end_time: Some(at(61)),
            ..fields()
        },
    );
    let e_error = event(
        e,
        EventKind::Update,
        13,
        at(62),
        RunFields {
            error: Some(Payload::inline("\"boom\"")),
            ..fields()
        },
    );

    let events = vec![
        a_end,
        a_start,
        b_start,
        b_retry,
        c_update,
        c_earlier_end,
        c_end,
        c_start,
        c_later_end,
        d_beat,
        d_end,
        e_error,
        e_end,
    ];
    let rest: Vec<RunEvent> = events.iter().skip(2).cloned().collect();
    write_each(&db, scope, &rest).await;
    assert_reference(&db, scope, &events, "adversarial").await;

    let b_read = db
        .storage
        .get_run(&scope, b.run_id, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(b_read.summary.event_count, 2);
    let c_read = db
        .storage
        .get_run(&scope, c.run_id, None)
        .await
        .unwrap()
        .unwrap();
    assert!(c_read.summary.tags.is_empty());
    assert_eq!(c_read.summary.metadata["k"], "v");
    assert_eq!(c_read.summary.end_time, Some(at(25)));
    assert_eq!(c_read.summary.tokens.total_tokens, Some(9));
    let d_read = db
        .storage
        .get_run(&scope, d.run_id, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(d_read.outputs.unwrap().text, r#"{"final":true}"#);
    assert_eq!(d_read.summary.last_heartbeat_at, Some(at(50)));
    let e_read = db
        .storage
        .get_run(&scope, e.run_id, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(e_read.summary.status, RunStatus::Error);
    db.drop().await;
}

/// A small deterministic generator (xorshift64*), so failures reproduce.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[usize::try_from(self.below(items.len() as u64)).unwrap()]
    }
}

const HASH: &str = "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";

fn random_payload(rng: &mut Rng, label: &str) -> Payload {
    let text = format!(
        "{{\"{label}\":\"{}\"}}",
        rng.pick(&["a", "b", "ü", "日本", ""])
    );
    if rng.chance(15) {
        let pointer =
            BlobPointer::new(70_000, HASH, format!("payloads/x/{label}.json.zst")).unwrap();
        Payload::offloaded(text, pointer)
    } else {
        Payload::inline(text)
    }
}

fn random_fields(rng: &mut Rng, start: Timestamp) -> RunFields {
    let mut f = RunFields::default();
    let some = |rng: &mut Rng| rng.chance(40);
    if some(rng) {
        f.name = Some(rng.pick(&["alpha", "beta", ""]).to_owned());
    }
    if some(rng) {
        f.run_type = Some(RunType::new(rng.pick(&["llm", "chain", "tool"])));
    }
    if some(rng) {
        f.end_time = Some(
            start.saturating_add_micros(i64::try_from(rng.below(4)).unwrap() * 1_000_000 - 500),
        );
    }
    if some(rng) {
        f.thread_id = Some(rng.pick(&["t1", "t2"]).to_owned());
    }
    if some(rng) {
        f.model = Some(rng.pick(&["gpt", "claude"]).to_owned());
    }
    if some(rng) {
        let n = rng.below(3);
        f.tags = Some((0..n).map(|i| format!("tag{i}")).collect());
    }
    if some(rng) {
        let n = rng.below(3);
        f.metadata = Some(
            (0..n)
                .map(|i| (format!("k{i}"), format!("v{}", rng.below(3))))
                .collect(),
        );
    }
    if some(rng) {
        f.inputs = Some(random_payload(rng, "in"));
    }
    if some(rng) {
        f.outputs = Some(random_payload(rng, "out"));
    }
    if rng.chance(15) {
        f.error = Some(random_payload(rng, "err"));
    }
    if some(rng) {
        f.extra = Some(random_payload(rng, "extra"));
    }
    if some(rng) {
        f.tokens = TokenUsage {
            prompt_tokens: Some(rng.below(100)),
            completion_tokens: rng.chance(50).then(|| rng.below(100)),
            total_tokens: Some(rng.below(200)),
        };
    }
    if some(rng) {
        f.cost = CostUsage {
            prompt_cost: Some(Usd::from_nanos(
                i64::try_from(rng.below(1_000_000)).unwrap(),
            )),
            completion_cost: None,
            total_cost: Some(Usd::from_nanos(
                i64::try_from(rng.below(5_000_000)).unwrap(),
            )),
        };
    }
    if rng.chance(10) {
        f.reference_example_id = Some(ExampleId::from_uuid(Uuid::from_u128(u128::from(
            rng.next(),
        ))));
    }
    if rng.chance(10) {
        f.attributes = Some(r#"{"span":{"a":1}}"#.to_owned());
        f.links = Some("[]".to_owned());
        f.usage_details = Some(r#"{"cache":1}"#.to_owned());
    }
    if rng.chance(10) {
        f.first_token_time = Some(start.saturating_add_micros(1_000));
    }
    f
}

fn random_scenario(rng: &mut Rng, scope: WorkspaceScope, runs: usize) -> Vec<RunEvent> {
    let mut events = Vec::new();
    let mut traces: Vec<(TraceId, RunId, Timestamp)> = Vec::new();
    for _ in 0..runs {
        // A new trace, or a child of an existing run.
        let start = at(i64::try_from(rng.below(30)).unwrap());
        let (trace, parent) = match traces.last().copied() {
            Some((trace, parent, _)) if rng.chance(50) => (trace, Some(parent)),
            _ => {
                let (trace, _) = root();
                (trace, None)
            }
        };
        let run = parent.map_or_else(|| RunId::from_uuid(trace.as_uuid()), |_| RunId::new_v7());
        traces.push((trace, run, start));
        let identity = identity(scope, trace, run, start);
        for _ in 0..=rng.below(5) {
            let kind = EventKind::ALL[usize::try_from(rng.below(4)).unwrap()];
            // Few distinct receive times and seqs, so ties happen.
            let received =
                start.saturating_add_micros(i64::try_from(rng.below(3)).unwrap() * 1_000_000);
            let mut fields = random_fields(rng, start);
            if parent.is_some() && rng.chance(70) {
                fields.parent_run_id = parent;
            }
            events.push(event(identity, kind, rng.below(4), received, fields));
        }
    }
    events
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn random_event_sets_read_like_the_reference_before_and_after_merges() {
    let db = TestDb::new().await;
    let scope = scope();
    let mut rng = Rng(0x0dd_c0ff_ee15_600d);
    let mut events = random_scenario(&mut rng, scope, 150);
    // Adversarial delivery: a shuffled order, in writes of 1 to 5 events.
    for i in (1..events.len()).rev() {
        let j = usize::try_from(rng.below(i as u64 + 1)).unwrap();
        events.swap(i, j);
    }
    let mut rest = events.as_slice();
    while !rest.is_empty() {
        let n = usize::try_from(1 + rng.below(5)).unwrap().min(rest.len());
        db.storage
            .write(WriteBatch::of_events(scope, rest[..n].to_vec()))
            .await
            .unwrap();
        rest = &rest[n..];
    }
    assert_reference(&db, scope, &events, "unmerged parts").await;

    // Background merges combine states in any order with the same result.
    for table in ["run_events", "runs"] {
        db.raw
            .query_raw(&format!("OPTIMIZE TABLE {table} FINAL"))
            .execute()
            .await
            .unwrap();
    }
    assert_reference(&db, scope, &events, "after OPTIMIZE FINAL").await;

    // Replaying the same events changes no field, only the counts.
    write_each(&db, scope, &events[..20]).await;
    for expected in MergedRun::merge(&events[..20]) {
        let id = expected.identity;
        let stored = db
            .storage
            .get_run(&scope, id.run_id, Some(id.trace_id))
            .await
            .unwrap()
            .unwrap();
        let full = MergedRun::merge(events.iter().filter(|e| e.identity == id))
            .remove(0)
            .detail();
        assert_eq!(stored.inputs, full.inputs);
        assert_eq!(stored.summary.name, full.summary.name);
        assert_eq!(stored.summary.status, full.summary.status);
        assert!(stored.summary.event_count > full.summary.event_count);
    }
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn tenants_never_see_each_others_runs() {
    let db = TestDb::new().await;
    let alice = scope();
    let bob = WorkspaceScope::new(WorkspaceId::new_v7());
    let (trace, run) = root();
    // The same run id in two workspaces holds different values.
    for (scope, name) in [(alice, "alice"), (bob, "bob")] {
        let event = event(
            identity(scope, trace, run, at(0)),
            EventKind::Start,
            1,
            at(0),
            RunFields {
                name: Some(name.into()),
                ..fields()
            },
        );
        write_each(&db, scope, &[event]).await;
    }
    let read = |scope| {
        let storage = db.storage.clone();
        async move {
            storage
                .get_run(&scope, run, None)
                .await
                .unwrap()
                .map(|r| r.summary.name)
        }
    };
    assert_eq!(read(alice).await, Some(Some("alice".into())));
    assert_eq!(read(bob).await, Some(Some("bob".into())));
    let carol = WorkspaceScope::new(WorkspaceId::new_v7());
    assert_eq!(read(carol).await, None);
    let key = [RunKey {
        trace_id: trace,
        run_id: run,
    }];
    let names: Vec<_> = db
        .storage
        .get_runs(&bob, &key)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.summary.name)
        .collect();
    assert_eq!(names, [Some("bob".to_owned())]);
    assert!(db.storage.get_runs(&carol, &key).await.unwrap().is_empty());
    assert!(
        db.storage
            .get_traces(&carol, &[trace])
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        db.storage
            .run_identities(&carol, &[run])
            .await
            .unwrap()
            .is_empty()
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn identities_attachments_and_missing_runs() {
    let db = TestDb::new().await;
    let scope = scope();
    let (trace, run) = root();
    let id = identity(scope, trace, run, at(0));
    let other = identity(scope, trace, RunId::new_v7(), at(1));
    let dotted = orrery_core::dotted_order::DottedOrder::root(at(0), run).to_text();
    let start = event(
        id,
        EventKind::Start,
        1,
        at(0),
        RunFields {
            dotted_order: Some(dotted.clone()),
            ..fields()
        },
    );
    let child_end = event(
        other,
        EventKind::End,
        2,
        at(2),
        RunFields {
            end_time: Some(at(2)),
            ..fields()
        },
    );
    let attachment = |name: &str, seq: u64, size: u64| RunAttachment {
        identity: id,
        attachment: Attachment {
            name: name.to_owned(),
            content_type: "text/plain".to_owned(),
            size_bytes: size,
            blake3: HASH.to_owned(),
            blob_key: format!("attachments/x/{name}/{seq}"),
        },
        seq,
        received_at: at(3),
    };
    let mut batch = WriteBatch::of_events(scope, vec![start, child_end]);
    batch.attachments = vec![attachment("b.txt", 1, 10), attachment("a.txt", 1, 5)];
    db.storage.write(batch).await.unwrap();
    // A later upload of the same name replaces the earlier one.
    let mut again = WriteBatch::new(scope);
    again.attachments = vec![attachment("a.txt", 2, 7)];
    db.storage.write(again).await.unwrap();

    let detail = db
        .storage
        .get_run(&scope, run, None)
        .await
        .unwrap()
        .unwrap();
    let names: Vec<(&str, u64)> = detail
        .attachments
        .iter()
        .map(|a| (a.name.as_str(), a.size_bytes))
        .collect();
    assert_eq!(names, [("a.txt", 7), ("b.txt", 10)]);
    assert_eq!(detail.attachments[0].blake3, HASH);
    assert_eq!(detail.attachments[0].blob_key, "attachments/x/a.txt/2");
    // The orphan sweep's lookup sees every version's key, and only the
    // runs and workspace asked about.
    let keys: Vec<String> = ["a.txt/1", "a.txt/2", "b.txt/1", "c.txt/1"]
        .iter()
        .map(|k| format!("attachments/x/{k}"))
        .collect();
    let mut referenced: Vec<String> = db
        .storage
        .referenced_attachment_keys(&scope, &[run], &keys)
        .await
        .unwrap()
        .into_iter()
        .collect();
    referenced.sort();
    assert_eq!(referenced, keys[..3].to_vec());
    let elsewhere = db
        .storage
        .referenced_attachment_keys(&scope, &[other.run_id], &keys)
        .await
        .unwrap();
    assert!(elsewhere.is_empty());
    let other_scope = self::scope();
    assert!(
        db.storage
            .referenced_attachment_keys(&other_scope, &[run], &keys)
            .await
            .unwrap()
            .is_empty()
    );
    // Many runs at once: attachments by run, unknown keys and a known
    // run id under another trace are absent.
    let many = db
        .storage
        .get_runs(
            &scope,
            &[
                RunKey {
                    trace_id: trace,
                    run_id: run,
                },
                RunKey {
                    trace_id: trace,
                    run_id: other.run_id,
                },
                RunKey {
                    trace_id: TraceId::from_uuid(Uuid::now_v7()),
                    run_id: run,
                },
                RunKey {
                    trace_id: trace,
                    run_id: RunId::new_v7(),
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(many.len(), 2);
    for read in &many {
        if read.summary.id == run {
            assert_eq!(read.attachments, detail.attachments);
        } else {
            assert!(read.attachments.is_empty());
        }
    }
    assert!(db.storage.get_runs(&scope, &[]).await.unwrap().is_empty());
    let too_many = vec![
        RunKey {
            trace_id: trace,
            run_id: run,
        };
        orrery_storage::MAX_RUN_LOOKUP + 1
    ];
    assert!(db.storage.get_runs(&scope, &too_many).await.is_err());

    let mut identities = db
        .storage
        .run_identities(&scope, &[run, other.run_id, RunId::new_v7()])
        .await
        .unwrap();
    identities.sort_by_key(|i| i.identity.start_time);
    assert_eq!(identities.len(), 2);
    assert_eq!(identities[0].identity, id);
    assert!(identities[0].has_start);
    assert_eq!(identities[0].dotted_order.as_deref(), Some(dotted.as_str()));
    assert_eq!(identities[1].identity, other);
    assert!(!identities[1].has_start);
    assert_eq!(identities[1].dotted_order, None);
    assert_eq!(identities[0].identity.project_id, project());

    assert!(
        db.storage
            .get_run(&scope, RunId::new_v7(), None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db.storage
            .get_run(&scope, run, Some(TraceId::from_uuid(Uuid::now_v7())))
            .await
            .unwrap()
            .is_none()
    );
    let _: RunIdentity = id;
    db.drop().await;
}
