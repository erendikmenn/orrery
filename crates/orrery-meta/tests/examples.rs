//! Example writes and reads against a real Postgres
//! (`docs/contracts/data-model.md` section 11,
//! `docs/contracts/langsmith-compat.md` section 7.2).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// The scenarios read best as one block each.
#![allow(clippy::too_many_lines)]

mod common;

use std::collections::BTreeMap;

use common::TestDb;
use orrery_core::dataset::VersionRef;
use orrery_core::ids::{DatasetId, ExampleId, RunId, WorkspaceScope};
use orrery_core::patch::Patch;
use orrery_core::run::{Attachment, BlobPointer};
use orrery_core::time::Timestamp;
use orrery_meta::{
    DatasetWrite, Example, ExampleChange, ExampleFilter, ExamplePaging, ExampleUpdate,
    ExampleValue, KeptAttachments, MetaStore, NewDataset, NewExample, WriteError, WriteRejection,
    WrittenVersion,
};
use serde_json::{Map, Value, json};

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn attachment(name: &str, key: &str) -> Attachment {
    Attachment {
        name: name.to_owned(),
        content_type: "text/plain".to_owned(),
        size_bytes: 2,
        blake3: "c".repeat(64),
        blob_key: key.to_owned(),
    }
}

fn new_example(id: ExampleId, inputs: &str, splits: &[&str]) -> NewExample {
    NewExample {
        id,
        created_at: None,
        inputs: ExampleValue::Inline(inputs.to_owned()),
        outputs: None,
        metadata: Map::new(),
        splits: if splits.is_empty() {
            vec!["base".to_owned()]
        } else {
            splits.iter().map(|s| (*s).to_owned()).collect()
        },
        source_run_id: None,
        attachments: BTreeMap::new(),
    }
}

async fn write(
    meta: &MetaStore,
    scope: &WorkspaceScope,
    dataset_id: DatasetId,
    changes: Vec<ExampleChange>,
) -> Result<WrittenVersion, WriteError> {
    meta.examples()
        .write(
            scope,
            vec![DatasetWrite {
                dataset_id,
                changes,
            }],
        )
        .await
        .map(|mut versions| versions.remove(0))
}

fn rejection(result: Result<WrittenVersion, WriteError>) -> WriteRejection {
    match result {
        Err(WriteError::Rejected(rejection)) => rejection,
        other => panic!("expected a rejection, got {other:?}"),
    }
}

async fn dataset(meta: &MetaStore, scope: &WorkspaceScope, name: &str) -> DatasetId {
    meta.datasets()
        .create(
            scope,
            NewDataset {
                name: name.to_owned(),
                ..NewDataset::default()
            },
        )
        .await
        .unwrap()
        .id
}

async fn read(
    meta: &MetaStore,
    scope: &WorkspaceScope,
    id: DatasetId,
    at: VersionRef,
) -> Vec<Example> {
    let version = meta
        .datasets()
        .resolve(scope, id, &at)
        .await
        .unwrap()
        .unwrap();
    meta.examples()
        .list(
            scope,
            id,
            (version.version, version.latest),
            &ExampleFilter::default(),
            ExamplePaging::Offset {
                offset: 0,
                limit: 100,
            },
        )
        .await
        .unwrap()
        .items
}

/// The dataset's counts equal a recount of its current revisions.
async fn assert_counts(db: &TestDb, id: DatasetId) {
    let (count, recount): (i64, i64) = sqlx::query_as(
        "SELECT d.example_count, (SELECT count(*) FROM example_revisions r \
           WHERE r.dataset_id = d.id AND r.version_to IS NULL) FROM datasets d WHERE d.id = $1",
    )
    .bind(id.as_uuid())
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(count, recount);
    let stored: Vec<(String, i64)> = sqlx::query_as(
        "SELECT split, example_count FROM dataset_splits WHERE dataset_id = $1 ORDER BY split",
    )
    .bind(id.as_uuid())
    .fetch_all(db.pool())
    .await
    .unwrap();
    let counted: Vec<(String, i64)> = sqlx::query_as(
        "SELECT s.split, count(*) FROM example_revisions r, unnest(r.splits) AS s (split) \
         WHERE r.dataset_id = $1 AND r.version_to IS NULL GROUP BY s.split ORDER BY s.split",
    )
    .bind(id.as_uuid())
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(stored, counted);
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn creates_follow_the_id_rules_all_or_nothing() {
    let db = TestDb::new().await;
    let meta = &db.meta;
    let scope = db.scope().await;
    let other_workspace = db.scope().await;
    let qa = dataset(meta, &scope, "qa").await;
    let other = dataset(meta, &scope, "other").await;
    let (a, b) = (ExampleId::new_v7(), ExampleId::new_v7());

    // Unknown ids are created, with NUL kept in the inputs text and
    // replaced in the metadata.
    let mut first = new_example(a, r#"{"t":"x\u0000y"}"#, &["train"]);
    first.metadata = object(&json!({"k": "x\u{0}y"}));
    let client_time = Timestamp::parse("2026-01-02T03:04:05.678901Z").unwrap();
    first.created_at = Some(client_time);
    let v1 = write(
        meta,
        &scope,
        qa,
        vec![
            ExampleChange::Create(first),
            ExampleChange::Create(new_example(b, r#"{"q":2}"#, &[])),
        ],
    )
    .await
    .unwrap();
    assert_eq!((v1.version, v1.example_ids.clone()), (1, vec![a, b]));
    let at_v1 = read(meta, &scope, qa, VersionRef::Latest).await;
    let stored_a = at_v1.iter().find(|e| e.id == a).unwrap();
    assert_eq!(
        stored_a.inputs,
        ExampleValue::Inline(r#"{"t":"x\u0000y"}"#.to_owned())
    );
    assert_eq!(stored_a.metadata["k"], "x\u{FFFD}y");
    assert_eq!(stored_a.created_at, client_time);
    assert_eq!(stored_a.modified_at, v1.created_at);
    assert_eq!(stored_a.splits, ["train"]);
    let stored_b = at_v1.iter().find(|e| e.id == b).unwrap();
    assert_eq!(stored_b.created_at, v1.created_at);
    // Newest first: b (created at the version time) before a.
    assert_eq!(at_v1.iter().map(|e| e.id).collect::<Vec<_>>(), [b, a]);

    // A live example of the dataset: 409 for the whole write, nothing
    // written (the other create of the request is not stored either).
    let c = ExampleId::new_v7();
    let refused = write(
        meta,
        &scope,
        qa,
        vec![
            ExampleChange::Create(new_example(c, "{}", &[])),
            ExampleChange::Create(new_example(a, "{}", &[])),
        ],
    )
    .await;
    assert_eq!(rejection(refused), WriteRejection::ExampleExists(a));
    let after = meta.datasets().get(&scope, qa).await.unwrap().unwrap();
    assert_eq!((after.latest_version, after.example_count), (1, 2));
    assert!(
        meta.examples()
            .dataset_of(&scope, c)
            .await
            .unwrap()
            .is_none()
    );

    // An example of another dataset of the workspace, live or deleted: 409.
    let refused = write(
        meta,
        &scope,
        other,
        vec![ExampleChange::Create(new_example(a, "{}", &[]))],
    )
    .await;
    assert_eq!(rejection(refused), WriteRejection::ExampleInOtherDataset(a));

    // A deleted example of the dataset is reopened on the same row.
    let v2 = write(meta, &scope, qa, vec![ExampleChange::Delete(a)])
        .await
        .unwrap();
    assert_eq!(v2.version, 2);
    let refused = write(
        meta,
        &scope,
        other,
        vec![ExampleChange::Create(new_example(a, "{}", &[]))],
    )
    .await;
    assert_eq!(rejection(refused), WriteRejection::ExampleInOtherDataset(a));
    let v3 = write(
        meta,
        &scope,
        qa,
        vec![ExampleChange::Create(new_example(
            a,
            r#"{"again":true}"#,
            &["test"],
        ))],
    )
    .await
    .unwrap();
    let reopened = meta
        .examples()
        .get(&scope, qa, a, v3.version, true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reopened.version, 3);
    assert_eq!(reopened.created_at, client_time);
    assert_eq!(reopened.splits, ["test"]);
    // Version 1 still holds the first revision, version 2 none.
    let old = meta
        .examples()
        .get(&scope, qa, a, 1, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.inputs, stored_a.inputs);
    assert!(
        meta.examples()
            .get(&scope, qa, a, 2, false)
            .await
            .unwrap()
            .is_none()
    );

    // Another workspace may use the same id; nothing leaks either way.
    let theirs = dataset(meta, &other_workspace, "qa").await;
    write(
        meta,
        &other_workspace,
        theirs,
        vec![ExampleChange::Create(new_example(a, "{}", &[]))],
    )
    .await
    .unwrap();
    assert_eq!(
        meta.examples()
            .dataset_of(&other_workspace, a)
            .await
            .unwrap(),
        Some(theirs)
    );
    assert_eq!(
        meta.examples().dataset_of(&scope, a).await.unwrap(),
        Some(qa)
    );
    // Another workspace's dataset cannot be written.
    let refused = write(
        meta,
        &scope,
        theirs,
        vec![ExampleChange::Create(new_example(
            ExampleId::new_v7(),
            "{}",
            &[],
        ))],
    )
    .await;
    assert_eq!(rejection(refused), WriteRejection::DatasetNotFound(theirs));

    // Duplicates in one write, updates and deletes of unknown examples.
    let d = ExampleId::new_v7();
    let refused = write(
        meta,
        &scope,
        qa,
        vec![
            ExampleChange::Create(new_example(d, "{}", &[])),
            ExampleChange::Delete(d),
        ],
    )
    .await;
    assert_eq!(rejection(refused), WriteRejection::DuplicateExample(d));
    for change in [
        ExampleChange::Delete(d),
        ExampleChange::Update(ExampleUpdate::of(d)),
    ] {
        let refused = write(meta, &scope, qa, vec![change]).await;
        assert_eq!(rejection(refused), WriteRejection::ExampleNotFound(d));
    }
    assert_eq!(
        rejection(write(meta, &scope, qa, Vec::new()).await),
        WriteRejection::Empty
    );
    assert_counts(&db, qa).await;
    assert_counts(&db, other).await;
    // Writes are counted by outcome.
    let metrics = orrery_core::metrics::encode();
    for outcome in ["ok", "rejected"] {
        let line = format!(
            r#"orrery_store_queries_total{{operation="examples_write",outcome="{outcome}"}}"#
        );
        assert!(metrics.contains(&line), "{line}");
    }
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn updates_make_revisions_and_reads_select_versions() {
    let db = TestDb::new().await;
    let meta = &db.meta;
    let scope = db.scope().await;
    let qa = dataset(meta, &scope, "qa").await;
    let (a, b) = (ExampleId::new_v7(), ExampleId::new_v7());
    let run = RunId::new_v7();
    let pointer: BlobPointer = format!(
        "orrery-blob:v1:70000:{}:examples/{}/{qa}/{a}/u/inputs.json.zst",
        "d".repeat(64),
        scope.workspace_id()
    )
    .parse()
    .unwrap();
    let mut first = new_example(a, r#"{"q":1}"#, &["train"]);
    first.outputs = Some(ExampleValue::Inline(r#"{"a":1}"#.to_owned()));
    first.metadata = object(&json!({"stage": "one"}));
    first.source_run_id = Some(run);
    first.attachments = BTreeMap::from([
        ("img".to_owned(), attachment("img", "k-img")),
        ("doc".to_owned(), attachment("doc", "k-doc")),
    ]);
    let mut second = new_example(b, "{}", &[]);
    second.inputs = ExampleValue::Offloaded(pointer.clone());
    let v1 = write(
        meta,
        &scope,
        qa,
        vec![ExampleChange::Create(first), ExampleChange::Create(second)],
    )
    .await
    .unwrap();

    // An update replaces only what it names; unnamed fields carry over.
    let v2 = write(
        meta,
        &scope,
        qa,
        vec![ExampleChange::Update(ExampleUpdate {
            metadata: Some(object(&json!({"stage": "two"}))),
            splits: Some(vec!["test".to_owned(), "train".to_owned()]),
            added_attachments: BTreeMap::from([("new".to_owned(), attachment("new", "k-new"))]),
            kept_attachments: Some(KeptAttachments {
                retain: Vec::new(),
                rename: vec![("doc".to_owned(), "paper".to_owned())],
            }),
            ..ExampleUpdate::of(a)
        })],
    )
    .await
    .unwrap();
    let now = meta
        .examples()
        .get(&scope, qa, a, v2.version, true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(now.version, 2);
    assert_eq!(now.inputs, ExampleValue::Inline(r#"{"q":1}"#.to_owned()));
    assert_eq!(
        now.outputs,
        Some(ExampleValue::Inline(r#"{"a":1}"#.to_owned()))
    );
    assert_eq!(now.metadata, object(&json!({"stage": "two"})));
    assert_eq!(now.splits, ["test", "train"]);
    assert_eq!(now.source_run_id, Some(run));
    assert_eq!(
        now.attachments
            .iter()
            .map(|a| (a.name.as_str(), a.blob_key.as_str()))
            .collect::<Vec<_>>(),
        [("new", "k-new"), ("paper", "k-doc")]
    );
    assert_eq!(now.modified_at, v2.created_at);
    assert!(now.modified_at > v1.created_at);

    // Inputs and outputs are replaced or cleared; attachments kept whole
    // without operations; an unknown kept name refuses the write.
    let v3 = write(
        meta,
        &scope,
        qa,
        vec![
            ExampleChange::Update(ExampleUpdate {
                inputs: Some(ExampleValue::Inline(r#"{"q":3}"#.to_owned())),
                outputs: Patch::Clear,
                ..ExampleUpdate::of(a)
            }),
            ExampleChange::Update(ExampleUpdate {
                outputs: Patch::Set(ExampleValue::Inline(r#"{"b":1}"#.to_owned())),
                ..ExampleUpdate::of(b)
            }),
        ],
    )
    .await
    .unwrap();
    let a3 = meta
        .examples()
        .get(&scope, qa, a, 3, true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a3.inputs, ExampleValue::Inline(r#"{"q":3}"#.to_owned()));
    assert_eq!(a3.outputs, None);
    assert_eq!(a3.attachments.len(), 2);
    let b3 = meta
        .examples()
        .get(&scope, qa, b, 3, true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(b3.inputs, ExampleValue::Offloaded(pointer));
    let refused = write(
        meta,
        &scope,
        qa,
        vec![ExampleChange::Update(ExampleUpdate {
            kept_attachments: Some(KeptAttachments {
                retain: vec!["img".to_owned()],
                rename: Vec::new(),
            }),
            ..ExampleUpdate::of(a)
        })],
    )
    .await;
    assert_eq!(rejection(refused), WriteRejection::UnknownAttachment(a));

    // A read of the latest version that a write overtakes between
    // resolving the version and listing still finds every example, with
    // the write's revisions.
    let resolved = meta
        .datasets()
        .resolve(&scope, qa, &VersionRef::Latest)
        .await
        .unwrap()
        .unwrap();
    write(
        meta,
        &scope,
        qa,
        vec![ExampleChange::Update(ExampleUpdate {
            metadata: Some(object(&json!({"stage": "raced"}))),
            ..ExampleUpdate::of(a)
        })],
    )
    .await
    .unwrap();
    let raced = meta
        .examples()
        .list(
            &scope,
            qa,
            (resolved.version, resolved.latest),
            &ExampleFilter::default(),
            ExamplePaging::Offset {
                offset: 0,
                limit: 100,
            },
        )
        .await
        .unwrap()
        .items;
    assert_eq!(raced.len(), 2);
    assert_eq!(
        raced.iter().find(|e| e.id == a).unwrap().metadata,
        object(&json!({"stage": "raced"}))
    );

    // A delete closes the revision; reads as of earlier versions still
    // see every revision as it was.
    write(meta, &scope, qa, vec![ExampleChange::Delete(b)])
        .await
        .unwrap();
    let latest = read(meta, &scope, qa, VersionRef::Latest).await;
    assert_eq!(latest.iter().map(|e| e.id).collect::<Vec<_>>(), [a]);
    let at_v1 = read(meta, &scope, qa, VersionRef::Number(1)).await;
    assert_eq!(at_v1.len(), 2);
    assert_eq!(
        at_v1.iter().find(|e| e.id == a).unwrap().metadata,
        object(&json!({"stage": "one"}))
    );
    let as_of = read(meta, &scope, qa, VersionRef::AsOf(v2.created_at)).await;
    assert_eq!(as_of.iter().find(|e| e.id == a).unwrap().version, 2);
    assert_eq!(
        read(meta, &scope, qa, VersionRef::AsOf(Timestamp::UNIX_EPOCH)).await,
        []
    );
    meta.datasets()
        .put_tag(&scope, qa, "prod", v3.version)
        .await
        .unwrap();
    let tagged = read(meta, &scope, qa, VersionRef::Tag("prod".to_owned())).await;
    assert_eq!(tagged.len(), 2);
    assert_counts(&db, qa).await;
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn lists_filter_page_and_find_examples_by_id() {
    let db = TestDb::new().await;
    let meta = &db.meta;
    let scope = db.scope().await;
    let qa = dataset(meta, &scope, "qa").await;
    let other = dataset(meta, &scope, "other").await;
    let mut ids = Vec::new();
    let mut changes = Vec::new();
    for i in 0..10_u32 {
        let id = ExampleId::new_v7();
        ids.push(id);
        let mut example = new_example(id, "{}", if i % 2 == 0 { &["even"] } else { &["odd"] });
        example.metadata = object(&json!({"i": i, "group": i % 3}));
        // Distinct creation times: newest first is the reverse.
        example.created_at = Some(Timestamp::from_micros(1_800_000_000_000_000 + i64::from(i)));
        changes.push(ExampleChange::Create(example));
    }
    let v1 = write(meta, &scope, qa, changes).await.unwrap();
    let elsewhere = ExampleId::new_v7();
    write(
        meta,
        &scope,
        other,
        vec![ExampleChange::Create(new_example(elsewhere, "{}", &[]))],
    )
    .await
    .unwrap();
    let list = |filter: ExampleFilter, paging: ExamplePaging<'static>| {
        let examples = meta.examples();
        async move {
            examples
                .list(&scope, qa, (v1.version, true), &filter, paging)
                .await
                .unwrap()
        }
    };
    let all = ExamplePaging::Offset {
        offset: 0,
        limit: 100,
    };
    let page = list(ExampleFilter::default(), all.clone()).await;
    let newest_first: Vec<ExampleId> = ids.iter().rev().copied().collect();
    assert_eq!(
        page.items.iter().map(|e| e.id).collect::<Vec<_>>(),
        newest_first
    );
    let even = list(
        ExampleFilter {
            splits: Some(vec!["even".to_owned(), "none".to_owned()]),
            ..ExampleFilter::default()
        },
        all.clone(),
    )
    .await;
    assert_eq!(even.items.len(), 5);
    let grouped = list(
        ExampleFilter {
            metadata: Some(object(&json!({"group": 0}))),
            ..ExampleFilter::default()
        },
        all.clone(),
    )
    .await;
    assert_eq!(grouped.items.len(), 4);
    let named = list(
        ExampleFilter {
            ids: Some(vec![ids[2], elsewhere]),
            ..ExampleFilter::default()
        },
        all,
    )
    .await;
    assert_eq!(
        named.items.iter().map(|e| e.id).collect::<Vec<_>>(),
        [ids[2]]
    );
    let offset = list(
        ExampleFilter::default(),
        ExamplePaging::Offset {
            offset: 8,
            limit: 100,
        },
    )
    .await;
    assert_eq!(
        offset.items.iter().map(|e| e.id).collect::<Vec<_>>(),
        [ids[1], ids[0]]
    );

    // Cursor pages, at the latest version and as of an older one.
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = meta
            .examples()
            .list(
                &scope,
                qa,
                (v1.version, true),
                &ExampleFilter::default(),
                ExamplePaging::Cursor {
                    cursor: cursor.as_deref(),
                    limit: 3,
                },
            )
            .await
            .unwrap();
        seen.extend(page.items.iter().map(|e| e.id));
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(seen, newest_first);
    write(meta, &scope, qa, vec![ExampleChange::Delete(ids[9])])
        .await
        .unwrap();
    let old = meta
        .examples()
        .list(
            &scope,
            qa,
            (v1.version, false),
            &ExampleFilter::default(),
            ExamplePaging::Cursor {
                cursor: None,
                limit: 100,
            },
        )
        .await
        .unwrap();
    assert_eq!(old.items.len(), 10);
    assert_eq!(old.next_cursor, None);

    // By id across datasets, at the latest version or as of a time.
    let found = meta
        .examples()
        .list_by_ids(
            &scope,
            None,
            &ExampleFilter {
                ids: Some(vec![ids[9], ids[0], elsewhere]),
                ..ExampleFilter::default()
            },
            0,
            100,
        )
        .await
        .unwrap();
    let mut found: Vec<ExampleId> = found.iter().map(|e| e.id).collect();
    found.sort_unstable();
    let mut expected = vec![ids[0], elsewhere];
    expected.sort_unstable();
    assert_eq!(found, expected);
    let as_of = meta
        .examples()
        .list_by_ids(
            &scope,
            Some(v1.created_at),
            &ExampleFilter {
                ids: Some(vec![ids[9], elsewhere]),
                ..ExampleFilter::default()
            },
            0,
            100,
        )
        .await
        .unwrap();
    assert_eq!(as_of.iter().map(|e| e.id).collect::<Vec<_>>(), [ids[9]]);
    let other_workspace = db.scope().await;
    assert!(
        meta.examples()
            .list_by_ids(
                &other_workspace,
                None,
                &ExampleFilter {
                    ids: Some(ids.clone()),
                    ..ExampleFilter::default()
                },
                0,
                100,
            )
            .await
            .unwrap()
            .is_empty()
    );
    let owners = meta
        .examples()
        .datasets_of(&scope, &[ids[9], elsewhere, ExampleId::new_v7()])
        .await
        .unwrap();
    assert_eq!(owners.len(), 2);
    assert_eq!((owners[&ids[9]], owners[&elsewhere]), (qa, other));
    // A deleted dataset's examples are gone.
    meta.datasets().delete(&scope, other).await.unwrap();
    assert_eq!(
        meta.examples().dataset_of(&scope, elsewhere).await.unwrap(),
        None
    );
    assert!(
        meta.examples()
            .datasets_of(&scope, &[elsewhere])
            .await
            .unwrap()
            .is_empty()
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_metadata_filter_sees_the_splits_as_a_read_returns_them() {
    let db = TestDb::new().await;
    let meta = &db.meta;
    let scope = db.scope().await;
    let qa = dataset(meta, &scope, "qa").await;
    let (a, b) = (ExampleId::new_v7(), ExampleId::new_v7());
    let mut first = new_example(a, "{}", &["train", "test"]);
    first.metadata = object(&json!({"k": 1}));
    let v1 = write(
        meta,
        &scope,
        qa,
        vec![
            ExampleChange::Create(first),
            ExampleChange::Create(new_example(b, "{}", &[])),
        ],
    )
    .await
    .unwrap();
    let v2 = write(
        meta,
        &scope,
        qa,
        vec![ExampleChange::Update(ExampleUpdate {
            splits: Some(vec!["dev".to_owned()]),
            ..ExampleUpdate::of(a)
        })],
    )
    .await
    .unwrap();
    assert!(v1.version < v2.version);
    let page = ExamplePaging::Offset {
        offset: 0,
        limit: 100,
    };
    let found = |metadata: Value, version: (i64, bool)| {
        let (examples, page) = (meta.examples(), page.clone());
        async move {
            let filter = ExampleFilter {
                metadata: Some(object(&metadata)),
                ..ExampleFilter::default()
            };
            let items = examples.list(&scope, qa, version, &filter, page).await;
            let items = items.unwrap().items;
            items.iter().map(|e| e.id).collect::<Vec<_>>()
        }
    };
    let (old, latest) = ((v1.version, false), (v2.version, true));

    // A list matches when it holds the listed items, in any order.
    for listed in [json!(["train"]), json!(["test", "train"])] {
        let filter = json!({"dataset_split": listed});
        assert_eq!(found(filter.clone(), old).await, [a], "{filter}");
        assert!(found(filter.clone(), latest).await.is_empty(), "{filter}");
    }
    let dev = json!({"dataset_split": ["dev"]});
    assert_eq!(found(dev.clone(), latest).await, [a]);
    assert!(found(dev, old).await.is_empty());
    assert_eq!(found(json!({"dataset_split": ["base"]}), latest).await, [b]);
    // With another key, both must hold; a string is not the list a read returns.
    let both = json!({"dataset_split": ["train"], "k": 1});
    assert_eq!(found(both, old).await, [a]);
    let other = json!({"dataset_split": ["train"], "k": 2});
    assert!(found(other, old).await.is_empty());
    assert!(
        found(json!({"dataset_split": "dev"}), latest)
            .await
            .is_empty()
    );

    // The lookup by id reads through the same filter.
    let by_id = |metadata: Value| {
        let examples = meta.examples();
        async move {
            let filter = ExampleFilter {
                ids: Some(vec![a, b]),
                metadata: Some(object(&metadata)),
                ..ExampleFilter::default()
            };
            let items = examples.list_by_ids(&scope, None, &filter, 0, 100).await;
            items.unwrap().iter().map(|e| e.id).collect::<Vec<_>>()
        }
    };
    assert_eq!(by_id(json!({"dataset_split": ["dev"], "k": 1})).await, [a]);
    assert!(by_id(json!({"dataset_split": ["train"]})).await.is_empty());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn concurrent_creates_of_one_id_conflict() {
    let db = TestDb::new().await;
    let meta = &db.meta;
    let scope = db.scope().await;
    let qa = dataset(meta, &scope, "qa").await;
    let other = dataset(meta, &scope, "other").await;

    // The pytest plugin's race: workers create the same deterministic id
    // at once. Exactly one wins; the others get ExampleExists.
    for _ in 0..5 {
        let id = ExampleId::new_v7();
        let attempts = (0..8).map(|_| {
            let meta = meta.clone();
            tokio::spawn(async move {
                write(
                    &meta,
                    &scope,
                    qa,
                    vec![ExampleChange::Create(new_example(id, "{}", &[]))],
                )
                .await
            })
        });
        let results = futures_join(attempts.collect()).await;
        let won = results.iter().filter(|r| r.is_ok()).count();
        assert_eq!(won, 1);
        for result in results.into_iter().filter(Result::is_err) {
            assert_eq!(rejection(result), WriteRejection::ExampleExists(id));
        }
    }
    // Across datasets the losers conflict too, whichever check sees it.
    let id = ExampleId::new_v7();
    let attempts = [qa, other].into_iter().map(|dataset_id| {
        let meta = meta.clone();
        tokio::spawn(async move {
            write(
                &meta,
                &scope,
                dataset_id,
                vec![ExampleChange::Create(new_example(id, "{}", &[]))],
            )
            .await
        })
    });
    let results = futures_join(attempts.collect()).await;
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    for result in results.into_iter().filter(Result::is_err) {
        let rejection = rejection(result);
        assert!(
            matches!(
                rejection,
                WriteRejection::ExampleIdTaken | WriteRejection::ExampleInOtherDataset(_)
            ),
            "{rejection:?}"
        );
    }
    // Versions of one dataset stay gapless and strictly ordered in time.
    let versions: Vec<(i64, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT version, created_at FROM dataset_versions WHERE dataset_id = $1 ORDER BY version",
    )
    .bind(qa.as_uuid())
    .fetch_all(db.pool())
    .await
    .unwrap();
    for (i, pair) in versions.windows(2).enumerate() {
        assert_eq!(pair[0].0, i64::try_from(i).unwrap() + 1);
        assert!(pair[1].1 > pair[0].1);
    }
    assert_counts(&db, qa).await;
    db.drop().await;
}

async fn futures_join(
    handles: Vec<tokio::task::JoinHandle<Result<WrittenVersion, WriteError>>>,
) -> Vec<Result<WrittenVersion, WriteError>> {
    let mut out = Vec::with_capacity(handles.len());
    for handle in handles {
        out.push(handle.await.unwrap());
    }
    out
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn previews_come_from_the_revision_of_a_version() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let meta = &db.meta;
    let id = dataset(meta, &scope, "previews").await;
    let (a, b, c, unknown) = (
        ExampleId::new_v7(),
        ExampleId::new_v7(),
        ExampleId::new_v7(),
        ExampleId::new_v7(),
    );
    let long = format!(r#"{{"q":"{}"}}"#, "😀a\u{301}👩\u{200d}💻".repeat(1_000));
    let mut with_outputs = new_example(b, r#"{"q":"b"}"#, &[]);
    with_outputs.outputs = Some(ExampleValue::Inline(r#"{"a":1}"#.to_owned()));
    // v1: a and b; v2: a updated, b deleted; v3: c created.
    write(
        meta,
        &scope,
        id,
        vec![
            ExampleChange::Create(new_example(a, r#"{"q":"a1"}"#, &[])),
            ExampleChange::Create(with_outputs),
        ],
    )
    .await
    .unwrap();
    let mut update = ExampleUpdate::of(a);
    update.inputs = Some(ExampleValue::Inline(long.clone()));
    write(
        meta,
        &scope,
        id,
        vec![ExampleChange::Update(update), ExampleChange::Delete(b)],
    )
    .await
    .unwrap();
    write(
        meta,
        &scope,
        id,
        vec![ExampleChange::Create(new_example(c, r#"{"q":"c"}"#, &[]))],
    )
    .await
    .unwrap();

    let examples = meta.examples();
    let names = [a, b, c, unknown];
    let at = |version| examples.previews(&scope, id, &names, version);
    let v1 = at(1).await.unwrap();
    assert_eq!(v1[&a].inputs.as_deref(), Some(r#"{"q":"a1"}"#));
    assert_eq!(v1[&b].outputs.as_deref(), Some(r#"{"a":1}"#));
    // c did not exist yet: its first revision.
    assert_eq!(v1[&c].inputs.as_deref(), Some(r#"{"q":"c"}"#));
    assert!(!v1.contains_key(&unknown));
    let v3 = at(3).await.unwrap();
    // The update, cut to 2,048 characters.
    let inputs = v3[&a].inputs.as_deref().unwrap();
    assert_eq!(inputs.chars().count(), 2_048);
    assert!(long.starts_with(inputs));
    // b was deleted at v2: its last revision.
    assert_eq!(v3[&b].inputs.as_deref(), Some(r#"{"q":"b"}"#));
    assert_eq!(v3[&c].outputs, None);

    // Another workspace and a deleted dataset show nothing.
    let other = db.scope().await;
    assert!(
        examples
            .previews(&other, id, &[a], 3)
            .await
            .unwrap()
            .is_empty()
    );
    meta.datasets().delete(&scope, id).await.unwrap();
    assert!(at(3).await.unwrap().is_empty());
    db.drop().await;
}

/// A JSON object nested `depth` levels (objects and arrays in turn).
fn nested_object(depth: usize) -> Map<String, Value> {
    let mut value = json!("leaf");
    for level in 1..depth {
        value = if level % 2 == 0 {
            json!({"k": value})
        } else {
            json!([value])
        };
    }
    object(&json!({"x": value}))
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn deeply_nested_metadata_reads_back_at_every_version() {
    // Writes accept metadata nested up to 1,000 levels (langsmith-compat
    // 2.5), deeper than serde_json's own limit of 128: every read returns
    // it, at the latest version and as of the versions that hold it.
    let db = TestDb::new().await;
    let meta = &db.meta;
    let scope = db.scope().await;
    let qa = dataset(meta, &scope, "deep").await;
    let depths = [127, 128, 254, 500];
    let mut changes = Vec::new();
    let mut ids = Vec::new();
    for depth in depths {
        let id = ExampleId::new_v7();
        let mut example = new_example(id, r#"{"q":1}"#, &[]);
        example.metadata = nested_object(depth);
        changes.push(ExampleChange::Create(example));
        ids.push(id);
    }
    let v1 = write(meta, &scope, qa, changes).await.unwrap();
    for (id, depth) in ids.iter().zip(depths) {
        let example = meta
            .examples()
            .get(&scope, qa, *id, v1.version, true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(example.metadata, nested_object(depth), "depth {depth}");
    }
    let listed = read(meta, &scope, qa, VersionRef::Latest).await;
    assert_eq!(listed.len(), depths.len());
    let by_ids = meta
        .examples()
        .list_by_ids(
            &scope,
            None,
            &ExampleFilter {
                ids: Some(ids.clone()),
                ..ExampleFilter::default()
            },
            0,
            100,
        )
        .await
        .unwrap();
    assert_eq!(by_ids.len(), depths.len());
    // A later version replaces them; the first still reads them.
    let v2 = write(
        meta,
        &scope,
        qa,
        ids.iter().map(|id| ExampleChange::Delete(*id)).collect(),
    )
    .await
    .unwrap();
    assert!(read(meta, &scope, qa, VersionRef::Latest).await.is_empty());
    let old = read(meta, &scope, qa, VersionRef::Number(v1.version)).await;
    assert_eq!(old.len(), depths.len());
    assert!(v2.version > v1.version);
    let example = meta
        .examples()
        .get(&scope, qa, ids[3], v1.version, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(example.metadata, nested_object(500));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_uploads_a_revision_points_to_are_found() {
    let db = TestDb::new().await;
    let meta = &db.meta;
    let scope = db.scope().await;
    let qa = dataset(meta, &scope, "qa").await;
    let (a, b) = (ExampleId::new_v7(), ExampleId::new_v7());
    let (offloaded, attached, unused) = (
        uuid::Uuid::now_v7(),
        uuid::Uuid::now_v7(),
        uuid::Uuid::now_v7(),
    );
    let ws = scope.workspace_id();
    let pointer: BlobPointer = format!(
        "orrery-blob:v1:70000:{}:examples/{ws}/{qa}/{a}/{offloaded}/inputs.json.zst",
        "d".repeat(64),
    )
    .parse()
    .unwrap();
    let mut example = new_example(a, "{}", &[]);
    example.inputs = ExampleValue::Offloaded(pointer);
    example.attachments = BTreeMap::from([(
        "img".to_owned(),
        attachment(
            "img",
            &format!("examples/{ws}/{qa}/{a}/{attached}/attachments/0"),
        ),
    )]);
    write(meta, &scope, qa, vec![ExampleChange::Create(example)])
        .await
        .unwrap();

    let asked = [(a, offloaded), (a, attached), (a, unused), (b, offloaded)];
    let found = meta
        .examples()
        .referenced_uploads(&scope, &asked)
        .await
        .unwrap();
    assert_eq!(found.len(), 2);
    assert!(found.contains(&(a, offloaded)) && found.contains(&(a, attached)));
    // Another workspace sees none of them.
    let other = db.scope().await;
    assert!(
        meta.examples()
            .referenced_uploads(&other, &asked)
            .await
            .unwrap()
            .is_empty()
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn caller_transaction_controls_revision_visibility_and_rollback() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let dataset = dataset(&db.meta, &scope, "transaction").await;
    let id = ExampleId::new_v7();
    let writes = || {
        vec![DatasetWrite {
            dataset_id: dataset,
            changes: vec![ExampleChange::Create(new_example(id, "{}", &[]))],
        }]
    };
    let mut tx = db.meta.pool().begin().await.unwrap();
    assert!(
        orrery_meta::Datasets::lock_write_with(&mut tx, &scope, dataset)
            .await
            .unwrap()
    );
    let written = orrery_meta::Examples::write_with(&mut tx, &scope, writes())
        .await
        .unwrap();
    assert_eq!(written[0].version, 1);
    assert!(
        db.meta
            .examples()
            .get(&scope, dataset, id, 0, true)
            .await
            .unwrap()
            .is_none()
    );
    tx.rollback().await.unwrap();
    assert!(
        db.meta
            .examples()
            .get(&scope, dataset, id, 0, true)
            .await
            .unwrap()
            .is_none()
    );
    let mut tx = db.meta.pool().begin().await.unwrap();
    assert!(
        orrery_meta::Datasets::lock_write_with(&mut tx, &scope, dataset)
            .await
            .unwrap()
    );
    let written = orrery_meta::Examples::write_with(&mut tx, &scope, writes())
        .await
        .unwrap();
    assert_eq!(written[0].version, 1, "rollback does not consume a version");
    tx.commit().await.unwrap();
    assert!(
        db.meta
            .examples()
            .get(&scope, dataset, id, 0, true)
            .await
            .unwrap()
            .is_some()
    );
    db.drop().await;
}
