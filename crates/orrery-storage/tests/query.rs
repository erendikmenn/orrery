//! Runs queries and changed-runs queries against the real ClickHouse from
//! `deploy/docker-compose.yml` (`just test-integration`).
//!
//! A dataset of runs is written through the writer; every filter, sort and
//! page is checked against a plain-Rust evaluation of the same filter over
//! the reference merge (`MergedRun::merge`).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
#![allow(clippy::too_many_lines)]

mod common;

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use common::{TestDb, at, event, identity, project};
use orrery_core::feedback::{NewFeedback, Score};
use orrery_core::filter::{CompareOp, FilterValue, RunField, RunFilter};
use orrery_core::ids::{FeedbackId, ProjectId, RunId, TraceId, WorkspaceId, WorkspaceScope};
use orrery_core::query::{
    ChangedRunsCursor, ChangedRunsQuery, RunQuery, RunSort, SortDirection, SortField, TimeRange,
};
use orrery_core::run::{EventKind, MergedRun, Payload, RunEvent, RunFields, RunSummary, RunType};
use orrery_core::time::Timestamp;
use orrery_core::usage::{CostUsage, TokenUsage, Usd};
use orrery_storage::{Storage, StorageError, WriteBatch};
use serde_json::json;
use uuid::Uuid;

fn other_project() -> ProjectId {
    ProjectId::from_uuid(Uuid::from_u128(0x0190_f3a0_0000_7000_8000_0000_0000_0002))
}

/// Run `i` of the dataset: varied fields, half in another project, every
/// third a child of the previous root, every fifth still open.
fn dataset(scope: WorkspaceScope) -> Vec<RunEvent> {
    let mut events = Vec::new();
    let mut last_root: Option<(TraceId, RunId)> = None;
    for i in 0..60_i64 {
        let start = at(i * 60);
        let child = i % 3 == 2;
        let (trace, run, parent) = match last_root {
            Some((trace, root)) if child => (trace, RunId::new_v7(), Some(root)),
            _ => {
                let uuid = Uuid::now_v7();
                let ids = (TraceId::from_uuid(uuid), RunId::from_uuid(uuid));
                last_root = Some(ids);
                (ids.0, ids.1, None)
            }
        };
        let mut id = identity(scope, trace, run, start);
        if i % 2 == 1 {
            id.project_id = other_project();
        }
        let run_type = ["llm", "chain", "tool"][usize::try_from(i % 3).unwrap()];
        let question = match i {
            7 => "Müşteri İSTANBUL şikayeti".to_owned(),
            _ if i % 6 == 0 => format!("Question {i} about Refunds"),
            _ => format!("hello {i}"),
        };
        let mut metadata = BTreeMap::new();
        if i % 2 == 1 {
            metadata.insert("user".to_owned(), format!("u{}", i % 4));
        }
        let start_fields = RunFields {
            name: [Some("alpha"), Some("beta"), Some("gamma"), None]
                [usize::try_from(i % 4).unwrap()]
            .map(str::to_owned),
            run_type: Some(RunType::new(run_type)),
            parent_run_id: parent,
            inputs: Some(Payload::inline(json!({ "q": question }).to_string())),
            tags: Some(
                [
                    (i % 2 == 0).then_some("even"),
                    (i % 3 == 0).then_some("three"),
                ]
                .into_iter()
                .flatten()
                .map(str::to_owned)
                .collect(),
            ),
            metadata: Some(metadata),
            model: (i % 3 == 0).then(|| "gpt-x".to_owned()),
            thread_id: (i % 4 != 3).then(|| format!("t{}", i % 3)),
            ..RunFields::default()
        };
        events.push(event(id, EventKind::Start, 1, start, start_fields));
        if i % 5 != 0 {
            let end = start.saturating_add_micros((i % 7) * 100_000);
            let end_fields = RunFields {
                end_time: Some(end),
                outputs: Some(Payload::inline(
                    json!({"answer": format!("done {i}")}).to_string(),
                )),
                error: (i % 11 == 0).then(|| Payload::inline("\"Boom happened\"")),
                tokens: TokenUsage {
                    total_tokens: (run_type == "llm").then_some(u64::try_from(i).unwrap() * 10),
                    ..TokenUsage::default()
                },
                cost: CostUsage {
                    total_cost: (run_type == "llm").then(|| Usd::from_nanos(i * 1_000)),
                    ..CostUsage::default()
                },
                ..RunFields::default()
            };
            events.push(event(id, EventKind::End, 2, end, end_fields));
        }
    }
    events
}

/// The value of a field of a run, for the reference evaluation.
fn field_value(run: &RunSummary, field: RunField) -> Option<FilterValue> {
    let text = |s: &Option<String>| s.clone().map(FilterValue::Text);
    match field {
        RunField::Id => Some(FilterValue::Id(run.id.as_uuid())),
        RunField::Name => text(&run.name),
        RunField::RunType => run
            .run_type
            .as_ref()
            .map(|t| FilterValue::Text(t.to_string())),
        RunField::Status => Some(FilterValue::Status(run.status)),
        RunField::StartTime => Some(FilterValue::Time(run.start_time)),
        RunField::EndTime => run.end_time.map(FilterValue::Time),
        RunField::LatencyMs => run.latency_ms.map(FilterValue::Number),
        RunField::FirstTokenTime => run.first_token_time.map(FilterValue::Time),
        #[allow(clippy::cast_precision_loss)]
        RunField::PromptTokens => run
            .tokens
            .prompt_tokens
            .map(|t| FilterValue::Number(t as f64)),
        #[allow(clippy::cast_precision_loss)]
        RunField::CompletionTokens => run
            .tokens
            .completion_tokens
            .map(|t| FilterValue::Number(t as f64)),
        #[allow(clippy::cast_precision_loss)]
        RunField::TotalTokens => run
            .tokens
            .total_tokens
            .map(|t| FilterValue::Number(t as f64)),
        RunField::PromptCost => run
            .cost
            .prompt_cost
            .map(|c| FilterValue::Number(c.to_dollars())),
        RunField::CompletionCost => run
            .cost
            .completion_cost
            .map(|c| FilterValue::Number(c.to_dollars())),
        RunField::TotalCost => run
            .cost
            .total_cost
            .map(|c| FilterValue::Number(c.to_dollars())),
        RunField::Model => text(&run.model),
        RunField::Provider => text(&run.provider),
        RunField::ThreadId => text(&run.thread_id),
        RunField::ReferenceExampleId => run
            .reference_example_id
            .map(|e| FilterValue::Id(e.as_uuid())),
        RunField::TraceId => Some(FilterValue::Id(run.trace_id.as_uuid())),
        RunField::ParentRunId => run.parent_run_id.map(|p| FilterValue::Id(p.as_uuid())),
        RunField::Error => text(&run.error_preview),
        RunField::IsRoot => Some(FilterValue::Bool(run.is_root)),
    }
}

fn compare(left: &FilterValue, right: &FilterValue) -> Option<Ordering> {
    match (left, right) {
        (FilterValue::Text(a), FilterValue::Text(b)) => Some(a.as_bytes().cmp(b.as_bytes())),
        (FilterValue::Id(a), FilterValue::Id(b)) => Some(a.cmp(b)),
        (FilterValue::Time(a), FilterValue::Time(b)) => Some(a.cmp(b)),
        (FilterValue::Number(a), FilterValue::Number(b)) => a.partial_cmp(b),
        (FilterValue::Bool(a), FilterValue::Bool(b)) => Some(a.cmp(b)),
        (FilterValue::Status(a), FilterValue::Status(b)) => Some(a.as_str().cmp(b.as_str())),
        _ => None,
    }
}

/// The search fold and tokenizer of data-model 4.3.
fn tokens(text: &str) -> Vec<String> {
    text.replace('İ', "I")
        .replace('ı', "i")
        .to_lowercase()
        .split(|c: char| c.is_ascii() && !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

fn search_matches(run: &MergedRun, text: &str) -> bool {
    let needles = tokens(text);
    [&run.fields.inputs, &run.fields.outputs, &run.fields.error]
        .iter()
        .filter_map(|p| p.as_ref())
        .any(|payload| {
            let have = tokens(&payload.text);
            needles.iter().all(|n| have.contains(n))
        })
}

/// A feedback entry of the fixture: key, score and value.
type Entry = (String, Option<f64>, Option<serde_json::Value>);

/// The reference evaluation of a filter (two-valued atoms).
fn matches(filter: &RunFilter, run: &MergedRun, feedback: &HashMap<RunId, Vec<Entry>>) -> bool {
    let summary = run.summary();
    match filter {
        RunFilter::And(children) => children.iter().all(|c| matches(c, run, feedback)),
        RunFilter::Or(children) => children.iter().any(|c| matches(c, run, feedback)),
        RunFilter::Not(child) => !matches(child, run, feedback),
        RunFilter::Compare { op, field, value } => match field_value(&summary, *field) {
            None => *op == CompareOp::Neq,
            Some(actual) => compare(&actual, value).is_some_and(|ordering| match op {
                CompareOp::Eq => ordering == Ordering::Equal,
                CompareOp::Neq => ordering != Ordering::Equal,
                CompareOp::Gt => ordering == Ordering::Greater,
                CompareOp::Gte => ordering != Ordering::Less,
                CompareOp::Lt => ordering == Ordering::Less,
                CompareOp::Lte => ordering != Ordering::Greater,
            }),
        },
        RunFilter::IsNull { field, is_null } => field_value(&summary, *field).is_none() == *is_null,
        RunFilter::In {
            field,
            values,
            includes_null,
        } => match field_value(&summary, *field) {
            None => *includes_null,
            Some(actual) => values
                .iter()
                .any(|v| compare(&actual, v) == Some(Ordering::Equal)),
        },
        RunFilter::HasTag(tag) => summary.tags.contains(tag),
        RunFilter::Metadata { key, value } => summary
            .metadata
            .get(key)
            .is_some_and(|v| value.as_ref().is_none_or(|expected| v == expected)),
        RunFilter::Feedback { key, score, value } => {
            feedback.get(&summary.id).is_some_and(|entries| {
                entries.iter().any(|(k, s, v)| {
                    k == key
                        && score.is_none_or(|condition| {
                            s.is_some_and(|s| condition.op.holds(&s, &condition.score))
                        })
                        && value
                            .as_ref()
                            .is_none_or(|condition| condition.holds(v.as_ref()))
                })
            })
        }
        RunFilter::Search(text) => search_matches(run, text),
    }
}

struct Fixture {
    db: TestDb,
    scope: WorkspaceScope,
    runs: Vec<MergedRun>,
    feedback: HashMap<RunId, Vec<Entry>>,
}

impl Fixture {
    async fn new() -> Self {
        let db = TestDb::new().await;
        let scope = common::scope();
        let mut events = dataset(scope);
        // Delivered in reverse, ends before starts.
        events.reverse();
        db.storage
            .write(WriteBatch::of_events(scope, events.clone()))
            .await
            .unwrap();
        // A run of another workspace in the same project and time range.
        let intruder = WorkspaceScope::new(WorkspaceId::new_v7());
        db.storage
            .write(WriteBatch::of_events(intruder, dataset(intruder)))
            .await
            .unwrap();
        let runs = MergedRun::merge(&events);
        let mut feedback: HashMap<RunId, Vec<Entry>> = HashMap::new();
        let mut entries = Vec::new();
        for (index, run) in runs.iter().enumerate().filter(|(i, _)| i % 4 == 0) {
            #[allow(clippy::cast_precision_loss)]
            let rating = (index % 3) as f64 / 2.0;
            let label = if index % 8 == 0 {
                json!(1)
            } else {
                json!(["good", "bad", "ugly"][index % 3])
            };
            let mut entry = NewFeedback::new(FeedbackId::new_v7(), "quality");
            entry.run_id = Some(run.identity.run_id);
            entry.score = Some(Score::Number(rating));
            entry.value = Some(label.clone());
            entries.push(entry);
            feedback.entry(run.identity.run_id).or_default().push((
                "quality".to_owned(),
                Some(rating),
                Some(label),
            ));
        }
        db.storage.create_feedback(&scope, entries).await.unwrap();
        Self {
            db,
            scope,
            runs,
            feedback,
        }
    }

    fn query() -> RunQuery {
        RunQuery::new(
            vec![project(), other_project()],
            TimeRange {
                from: at(0),
                to: at(3_600),
            },
        )
    }

    /// The expected runs of a query, in its order.
    fn expected(&self, query: &RunQuery) -> Vec<RunId> {
        let mut runs: Vec<&MergedRun> = self
            .runs
            .iter()
            .filter(|r| query.project_ids.contains(&r.identity.project_id))
            .filter(|r| query.time_range.contains(r.identity.start_time))
            .filter(|r| !query.root_only || r.is_root())
            .filter(|r| {
                query
                    .filter
                    .as_ref()
                    .is_none_or(|f| matches(f, r, &self.feedback))
            })
            .filter(|r| query.search.as_ref().is_none_or(|s| search_matches(r, s)))
            .collect();
        let key = |run: &MergedRun| -> Option<FilterValue> {
            let summary = run.summary();
            match query.sort.field {
                SortField::StartTime => None,
                SortField::LatencyMs => field_value(&summary, RunField::LatencyMs),
                SortField::TotalTokens => field_value(&summary, RunField::TotalTokens),
                SortField::TotalCost => field_value(&summary, RunField::TotalCost),
                SortField::Name => field_value(&summary, RunField::Name),
            }
        };
        runs.sort_by(|a, b| {
            let tie = (a.identity.start_time, a.identity.run_id)
                .cmp(&(b.identity.start_time, b.identity.run_id));
            let ordering = match (key(a), key(b)) {
                (Some(x), Some(y)) => compare(&x, &y).unwrap_or(Ordering::Equal).then(tie),
                (Some(_), None) => return Ordering::Less,
                (None, Some(_)) => return Ordering::Greater,
                (None, None) => tie,
            };
            match query.sort.direction {
                SortDirection::Asc => ordering,
                SortDirection::Desc => ordering.reverse(),
            }
        });
        runs.iter().map(|r| r.identity.run_id).collect()
    }

    /// Every page of a query, concatenated.
    async fn all_pages(&self, query: &RunQuery) -> Vec<RunSummary> {
        let mut query = query.clone();
        let mut all = Vec::new();
        for _ in 0..100 {
            let page = self
                .db
                .storage
                .query_runs(&self.scope, &query)
                .await
                .unwrap();
            assert!(page.items.len() <= query.limit as usize);
            all.extend(page.items);
            match page.next_cursor {
                Some(cursor) => query.cursor = Some(cursor),
                None => return all,
            }
        }
        panic!("pagination did not end");
    }

    async fn check(&self, query: &RunQuery, label: &str) {
        let expected = self.expected(query);
        let got: Vec<RunId> = self.all_pages(query).await.iter().map(|r| r.id).collect();
        assert_eq!(got, expected, "{label}");
    }
}

fn parse(filter: serde_json::Value) -> RunFilter {
    serde_json::from_value(filter).unwrap()
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn filters_match_the_reference_evaluation() {
    let fixture = Fixture::new().await;
    let trace = fixture.runs[0].identity.trace_id;
    let filters = [
        json!({"op": "eq", "field": "run_type", "value": "llm"}),
        json!({"op": "neq", "field": "name", "value": "alpha"}),
        json!({"op": "not", "filter": {"op": "eq", "field": "name", "value": "alpha"}}),
        json!({"op": "eq", "field": "name", "value": null}),
        json!({"op": "in", "field": "name", "values": ["beta", null]}),
        json!({"op": "in", "field": "status", "values": ["error", "pending"]}),
        json!({"op": "eq", "field": "status", "value": "success"}),
        json!({"op": "gt", "field": "latency_ms", "value": 300}),
        json!({"op": "lte", "field": "latency_ms", "value": 100}),
        json!({"op": "gte", "field": "total_tokens", "value": 300}),
        json!({"op": "gt", "field": "total_cost", "value": 0.000_030_5}),
        json!({"op": "in", "field": "total_tokens", "values": [30, 60, 999]}),
        json!({"op": "gte", "field": "start_time", "value": at(1_200).to_rfc3339()}),
        json!({"op": "lt", "field": "end_time", "value": at(600).to_rfc3339()}),
        json!({"op": "exists", "field": "end_time"}),
        json!({"op": "not_exists", "field": "model"}),
        json!({"op": "exists", "field": "error"}),
        json!({"op": "eq", "field": "error", "value": "\"Boom happened\""}),
        json!({"op": "eq", "field": "is_root", "value": false}),
        json!({"op": "in", "field": "is_root", "values": [true]}),
        json!({"op": "eq", "field": "trace_id", "value": trace.to_string()}),
        json!({"op": "in", "field": "id", "values": [
            fixture.runs[1].identity.run_id.to_string(),
            fixture.runs[5].identity.run_id.to_string(),
        ]}),
        json!({"op": "neq", "field": "id", "value": fixture.runs[2].identity.run_id.to_string()}),
        json!({"op": "exists", "field": "parent_run_id"}),
        json!({"op": "eq", "field": "thread_id", "value": "t1"}),
        json!({"op": "gt", "field": "name", "value": "alpha"}),
        json!({"op": "has_tag", "tag": "three"}),
        json!({"op": "metadata", "key": "user"}),
        json!({"op": "metadata", "key": "user", "value": "u1"}),
        json!({"op": "feedback", "key": "quality"}),
        json!({"op": "feedback", "key": "quality", "score_op": "gte", "score": 0.5}),
        json!({"op": "feedback", "key": "quality", "value_op": "eq", "value": "good"}),
        json!({"op": "feedback", "key": "quality", "value_op": "neq", "value": "bad"}),
        json!({"op": "feedback", "key": "quality", "value_op": "eq", "value": 1}),
        json!({"op": "feedback", "key": "quality", "value_op": "eq", "value": "1"}),
        json!({"op": "feedback", "key": "quality", "score_op": "lt", "score": 1,
               "value_op": "eq", "value": "bad"}),
        json!({"op": "search", "query": "refunds"}),
        json!({"op": "search", "query": "QUESTION refunds"}),
        json!({"op": "search", "query": "istanbul MÜŞTERİ"}),
        json!({"op": "search", "query": "boom"}),
        json!({"op": "or", "filters": [
            {"op": "and", "filters": [
                {"op": "eq", "field": "run_type", "value": "llm"},
                {"op": "not", "filter": {"op": "has_tag", "tag": "even"}}
            ]},
            {"op": "metadata", "key": "user", "value": "u3"}
        ]}),
    ];
    for filter in filters {
        let mut query = Fixture::query();
        query.filter = Some(parse(filter.clone()));
        query.limit = 200;
        let expected = fixture.expected(&query);
        fixture.check(&query, &filter.to_string()).await;
        // Every filter selects something and leaves something out, or the
        // check proves little.
        assert!(
            !expected.is_empty() && expected.len() < 60,
            "{filter}: {}",
            expected.len()
        );
    }

    let mut query = Fixture::query();
    query.search = Some("hello".to_owned());
    query.root_only = true;
    fixture.check(&query, "search + root_only").await;
    let mut one_project = Fixture::query();
    one_project.project_ids = vec![other_project()];
    one_project.time_range = TimeRange {
        from: at(600),
        to: at(1_800),
    };
    fixture
        .check(&one_project, "one project, narrower range")
        .await;
    fixture.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn every_sort_pages_through_every_run_once() {
    let fixture = Fixture::new().await;
    for field in [
        SortField::StartTime,
        SortField::LatencyMs,
        SortField::TotalTokens,
        SortField::TotalCost,
        SortField::Name,
    ] {
        for direction in [SortDirection::Asc, SortDirection::Desc] {
            let mut query = Fixture::query();
            query.sort = RunSort { field, direction };
            query.limit = 7;
            fixture
                .check(&query, &format!("{field:?} {direction:?}"))
                .await;
        }
    }

    // Feedback stats come with the page when asked.
    let page = fixture
        .db
        .storage
        .query_runs(&fixture.scope, &Fixture::query())
        .await
        .unwrap();
    assert!(page.items.iter().all(|r| r.feedback_stats.is_some()));
    let scored = page
        .items
        .iter()
        .find(|r| fixture.feedback.contains_key(&r.id))
        .unwrap();
    assert_eq!(scored.feedback_stats.as_ref().unwrap()["quality"].n, 1);
    let mut without = Fixture::query();
    without.include_feedback_stats = false;
    let page = fixture
        .db
        .storage
        .query_runs(&fixture.scope, &without)
        .await
        .unwrap();
    assert!(page.items.iter().all(|r| r.feedback_stats.is_none()));

    // Payload previews and merged fields come back.
    let first = fixture
        .runs
        .iter()
        .find(|r| r.fields.end_time.is_some())
        .unwrap();
    let mut by_trace = Fixture::query();
    by_trace.filter = Some(parse(json!({
        "op": "eq", "field": "trace_id", "value": first.identity.trace_id.to_string()
    })));
    by_trace.include_feedback_stats = false;
    let page = fixture
        .db
        .storage
        .query_runs(&fixture.scope, &by_trace)
        .await
        .unwrap();
    let read = page
        .items
        .iter()
        .find(|r| r.id == first.identity.run_id)
        .unwrap();
    assert_eq!(read, &first.summary());

    // Cursors of another order or list are refused.
    let mut query = Fixture::query();
    query.limit = 5;
    let cursor = fixture
        .db
        .storage
        .query_runs(&fixture.scope, &query)
        .await
        .unwrap()
        .next_cursor
        .unwrap();
    query.cursor = Some(cursor);
    query.sort.field = SortField::Name;
    assert!(matches!(
        fixture.db.storage.query_runs(&fixture.scope, &query).await,
        Err(StorageError::InvalidCursor)
    ));
    query.cursor = Some("fb1.e30".to_owned());
    assert!(matches!(
        fixture.db.storage.query_runs(&fixture.scope, &query).await,
        Err(StorageError::InvalidCursor)
    ));
    // An invalid query is refused before reaching the engine.
    query.project_ids.clear();
    assert!(matches!(
        fixture.db.storage.query_runs(&fixture.scope, &query).await,
        Err(StorageError::Invalid(_))
    ));
    fixture.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_page_that_ends_the_runs_has_no_cursor() {
    let fixture = Fixture::new().await;
    let mut query = Fixture::query();
    query.limit = u32::try_from(fixture.runs.len()).unwrap();
    let last = fixture
        .db
        .storage
        .query_runs(&fixture.scope, &query)
        .await
        .unwrap();
    assert_eq!(last.items.len(), fixture.runs.len());
    assert_eq!(
        last.next_cursor, None,
        "nothing follows a page that is full"
    );
    query.limit -= 1;
    let short = fixture
        .db
        .storage
        .query_runs(&fixture.scope, &query)
        .await
        .unwrap();
    assert_eq!(short.items.len(), fixture.runs.len() - 1);
    assert!(short.next_cursor.is_some(), "one run is left");
    fixture.db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn changed_runs_follow_the_receive_watermark() {
    let db = TestDb::new().await;
    let scope = common::scope();
    let received = |seconds: i64| Timestamp::now().saturating_add_micros(seconds * 1_000_000);
    // Ten runs started a month ago and received now, one of them ending
    // later (a long-running worker), and one received an hour ago.
    let long_ago = at(0);
    let mut events = Vec::new();
    let mut ids = Vec::new();
    for i in 0..10_i64 {
        let (trace, run) = common::root();
        let id = identity(scope, trace, run, long_ago.saturating_add_micros(i));
        ids.push(id);
        events.push(event(
            id,
            EventKind::Start,
            1,
            received(-3_600 + i),
            RunFields {
                name: Some(format!("run {i}")),
                ..RunFields::default()
            },
        ));
    }
    db.storage
        .write(WriteBatch::of_events(scope, events))
        .await
        .unwrap();
    let watermark = received(-60);
    let end = event(
        ids[3],
        EventKind::End,
        2,
        received(0),
        RunFields {
            end_time: Some(received(0)),
            ..RunFields::default()
        },
    );
    let fresh = event(
        ids[7],
        EventKind::Update,
        3,
        received(1),
        RunFields {
            tags: Some(vec!["late".to_owned()]),
            ..RunFields::default()
        },
    );
    db.storage
        .write(WriteBatch::of_events(scope, vec![end, fresh]))
        .await
        .unwrap();

    let query = ChangedRunsQuery::new(project(), watermark, 100);
    let changed = db.storage.changed_runs(&scope, &query).await.unwrap();
    let names: Vec<_> = changed.iter().map(|r| r.name.clone().unwrap()).collect();
    assert_eq!(names, ["run 3", "run 7"]);
    assert_eq!(changed[0].status, orrery_core::run::RunStatus::Success);
    assert_eq!(changed[0].start_time, ids[3].start_time);

    // An upper bound leaves out what arrived later (the rules' grace).
    let mut bounded = query.clone();
    bounded.until = Some(received(0));
    assert_eq!(
        db.storage
            .changed_runs(&scope, &bounded)
            .await
            .unwrap()
            .len(),
        1
    );
    // Keyset paging.
    let mut paged = query.clone();
    paged.limit = 1;
    let first = db.storage.changed_runs(&scope, &paged).await.unwrap();
    paged.after = ChangedRunsCursor::after(&first[0]);
    let second = db.storage.changed_runs(&scope, &paged).await.unwrap();
    assert_eq!(second[0].name.as_deref(), Some("run 7"));
    // Filters apply to the merged state; search needs a time range.
    let mut filtered = query.clone();
    filtered.filter = Some(parse(json!({"op": "has_tag", "tag": "late"})));
    assert_eq!(
        db.storage
            .changed_runs(&scope, &filtered)
            .await
            .unwrap()
            .len(),
        1
    );
    filtered.filter = Some(parse(json!({"op": "search", "query": "x"})));
    assert!(matches!(
        db.storage.changed_runs(&scope, &filtered).await,
        Err(StorageError::Invalid(_))
    ));
    // Several projects at once (dataset rules): a run of a second project
    // joins the receive order; a project without changes adds nothing.
    let second = ProjectId::new_v7();
    let (trace, run) = common::root();
    let mut elsewhere = identity(scope, trace, run, long_ago);
    elsewhere.project_id = second;
    let other_end = event(
        elsewhere,
        EventKind::End,
        4,
        received(0),
        RunFields {
            name: Some("other project".to_owned()),
            end_time: Some(received(0)),
            ..RunFields::default()
        },
    );
    db.storage
        .write(WriteBatch::of_events(scope, vec![other_end]))
        .await
        .unwrap();
    let both =
        ChangedRunsQuery::of_projects(vec![project(), second, ProjectId::new_v7()], watermark, 100);
    let names: Vec<_> = db
        .storage
        .changed_runs(&scope, &both)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.name.unwrap())
        .collect();
    assert_eq!(names.len(), 3);
    assert_eq!(names[2], "run 7");
    assert!(names.contains(&"other project".to_owned()));
    let only_second = ChangedRunsQuery::new(second, watermark, 100);
    assert_eq!(
        db.storage
            .changed_runs(&scope, &only_second)
            .await
            .unwrap()
            .len(),
        1
    );

    // Everything since an older watermark; nothing for another workspace.
    let all = ChangedRunsQuery::new(project(), received(-7_200), 100);
    assert_eq!(
        db.storage.changed_runs(&scope, &all).await.unwrap().len(),
        10
    );
    let other = WorkspaceScope::new(WorkspaceId::new_v7());
    assert!(
        db.storage
            .changed_runs(&other, &all)
            .await
            .unwrap()
            .is_empty()
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_heavy_read_past_the_queue_is_refused_at_once() {
    // ADR 0040: one turn, one place in the queue; a third heavy read is
    // answered unavailable (503 with Retry-After) without waiting.
    let db = TestDb::new().await;
    let scope = common::scope();
    let mut config = common::config(&db.name);
    config.reads.heavy_concurrency = 1;
    config.reads.heavy_queue = 1;
    config.reads.heavy_threads = 1;
    let storage = orrery_storage::ClickHouseStorage::new(config).unwrap();
    let range = TimeRange {
        from: at(0),
        to: at(3_600),
    };
    let turn = storage.hold_heavy_turn().await.unwrap();
    let queued = tokio::spawn({
        let storage = storage.clone();
        async move {
            storage
                .query_runs(&scope, &RunQuery::new(vec![project()], range))
                .await
        }
    });
    // The queued read takes its place before the next one asks.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let started = std::time::Instant::now();
    let refused = storage
        .query_runs(&scope, &RunQuery::new(vec![project()], range))
        .await;
    assert!(
        started.elapsed() < std::time::Duration::from_millis(500),
        "refused after {:?}",
        started.elapsed()
    );
    match refused {
        Err(StorageError::Unavailable { summary, .. }) => {
            assert_eq!(summary, "too many heavy reads at once");
        }
        other => panic!("not refused: {other:?}"),
    }
    drop(turn);
    assert!(queued.await.unwrap().unwrap().items.is_empty());
    storage.shutdown().await;
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn run_queries_wait_for_a_turn_of_the_heavy_reads() {
    let db = TestDb::new().await;
    let scope = common::scope();
    // A second handle on the same database: one heavy read at a time, and
    // a short deadline (a read gets 20 % more), so a wait for a turn ends.
    let mut config = common::config(&db.name);
    config.reads.heavy_concurrency = 1;
    config.query_timeout = std::time::Duration::from_secs(1);
    let storage = orrery_storage::ClickHouseStorage::new(config).unwrap();
    let range = TimeRange {
        from: at(0),
        to: at(3_600),
    };
    let runs = RunQuery::new(vec![project()], range);
    let changed = ChangedRunsQuery::new(project(), at(0), 10);
    assert!(
        storage
            .query_runs(&scope, &runs)
            .await
            .unwrap()
            .items
            .is_empty()
    );

    let turn = storage.hold_heavy_turn().await.unwrap();
    // Every heavy read waits for the turn and gives up at the deadline...
    assert!(matches!(
        storage.query_runs(&scope, &runs).await,
        Err(StorageError::Unavailable { .. })
    ));
    assert!(matches!(
        storage.changed_runs(&scope, &changed).await,
        Err(StorageError::Unavailable { .. })
    ));
    assert!(matches!(
        storage
            .project_feedback_stats(&scope, project(), Some(&range))
            .await,
        Err(StorageError::Unavailable { .. })
    ));
    // ...while reads of a few runs by id do not wait.
    assert_eq!(
        storage
            .get_run(&scope, RunId::new_v7(), None)
            .await
            .unwrap(),
        None
    );
    drop(turn);
    assert!(
        storage
            .changed_runs(&scope, &changed)
            .await
            .unwrap()
            .is_empty()
    );
    storage.shutdown().await;
    db.drop().await;
}
