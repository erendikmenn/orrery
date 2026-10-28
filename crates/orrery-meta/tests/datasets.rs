//! Datasets, versions and tags against a real Postgres
//! (`docs/contracts/data-model.md` section 11).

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

use common::TestDb;
use orrery_core::dataset::{DataType, VersionRef};
use orrery_core::ids::{DatasetId, ExampleId};
use orrery_core::patch::Patch;
use orrery_core::time::Timestamp;
use orrery_meta::{
    DATASET_NAME_CONSTRAINT, DatasetFilter, DatasetUpdate, DatasetWrite, ExampleChange,
    ExampleValue, ExperimentDataset, MetaError, NewDataset, NewExample, NewProject,
};
use serde_json::{Map, Value, json};

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn dataset(name: &str) -> NewDataset {
    NewDataset {
        name: name.to_owned(),
        ..NewDataset::default()
    }
}

fn create(id: ExampleId, splits: &[&str]) -> ExampleChange {
    ExampleChange::Create(NewExample {
        id,
        created_at: None,
        inputs: ExampleValue::Inline(r#"{"q":1}"#.to_owned()),
        outputs: None,
        metadata: Map::new(),
        splits: orrery_core::dataset::normalize_splits(
            "splits",
            splits.iter().map(|s| (*s).to_owned()),
        )
        .unwrap(),
        source_run_id: None,
        attachments: std::collections::BTreeMap::new(),
    })
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn datasets_are_created_read_listed_updated_and_deleted() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let other = db.scope().await;
    let datasets = db.meta.datasets();

    let created = datasets
        .create(
            &scope,
            NewDataset {
                description: Some("qa pairs".to_owned()),
                data_type: DataType::Chat,
                inputs_schema: Some(json!({"type": "object"})),
                transformations: Some(json!([{"path": ["a"], "transformation_type": "x"}])),
                metadata: object(&json!({"team": "a", "nul": "x\u{0}y"})),
                ..dataset("qa")
            },
        )
        .await
        .unwrap();
    assert_eq!(created.name, "qa");
    assert_eq!(created.data_type, DataType::Chat);
    assert_eq!(created.latest_version, 0);
    assert_eq!(created.latest_version_at, None);
    assert_eq!(created.example_count, 0);
    assert_eq!(created.metadata["nul"], "x\u{FFFD}y");
    assert_eq!(created.modified_at, created.created_at);
    assert_eq!(
        datasets.get(&scope, created.id).await.unwrap().unwrap(),
        created
    );

    // Names are unique among a workspace's live datasets only.
    let err = datasets.create(&scope, dataset("qa")).await.unwrap_err();
    assert!(err.violates(DATASET_NAME_CONSTRAINT), "{err}");
    let elsewhere = datasets.create(&other, dataset("qa")).await.unwrap();
    // Another workspace's dataset is invisible.
    assert_eq!(datasets.get(&scope, elsewhere.id).await.unwrap(), None);

    let second = datasets.create(&scope, dataset("qa-2")).await.unwrap();
    let page = datasets
        .list(&scope, &DatasetFilter::default(), 1, None)
        .await
        .unwrap();
    assert_eq!(page.items[0].id, second.id);
    let rest = datasets
        .list(
            &scope,
            &DatasetFilter::default(),
            1,
            page.next_cursor.as_deref(),
        )
        .await
        .unwrap();
    assert_eq!(rest.items[0].id, created.id);
    assert_eq!(rest.next_cursor, None);
    for (filter, expected) in [
        (
            DatasetFilter {
                name: Some("qa".to_owned()),
                ..DatasetFilter::default()
            },
            vec![created.id],
        ),
        (
            DatasetFilter {
                name_contains: Some("QA-".to_owned()),
                ..DatasetFilter::default()
            },
            vec![second.id],
        ),
        (
            DatasetFilter {
                data_type: Some(DataType::Kv),
                ..DatasetFilter::default()
            },
            vec![second.id],
        ),
        (
            DatasetFilter {
                metadata: Some(object(&json!({"team": "a"}))),
                ..DatasetFilter::default()
            },
            vec![created.id],
        ),
        (
            DatasetFilter {
                ids: Some(vec![second.id, elsewhere.id]),
                ..DatasetFilter::default()
            },
            vec![second.id],
        ),
    ] {
        let found: Vec<DatasetId> = datasets
            .list_offset(&scope, &filter, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .map(|d| d.id)
            .collect();
        assert_eq!(found, expected, "{filter:?}");
    }
    assert_eq!(
        datasets
            .list_offset(&scope, &DatasetFilter::default(), 1, 100)
            .await
            .unwrap()
            .len(),
        1
    );

    let updated = datasets
        .update(
            &scope,
            created.id,
            DatasetUpdate {
                name: Some("qa-renamed".to_owned()),
                description: Patch::Clear,
                outputs_schema: Patch::Set(json!({"type": "object"})),
                ..DatasetUpdate::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.name, "qa-renamed");
    assert_eq!(updated.description, None);
    assert_eq!(updated.inputs_schema, created.inputs_schema);
    assert!(updated.outputs_schema.is_some());
    assert!(updated.modified_at >= created.modified_at);
    let taken = datasets
        .update(
            &scope,
            second.id,
            DatasetUpdate {
                name: Some("qa-renamed".to_owned()),
                ..DatasetUpdate::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(taken, MetaError::Conflict { .. }));
    assert_eq!(
        datasets
            .update(&other, created.id, DatasetUpdate::default())
            .await
            .unwrap(),
        None
    );

    // Experiments and splits summarize a dataset.
    let examples = db.meta.examples();
    examples
        .write(
            &scope,
            vec![DatasetWrite {
                dataset_id: created.id,
                changes: vec![
                    create(ExampleId::new_v7(), &["train", "test"]),
                    create(ExampleId::new_v7(), &[]),
                ],
            }],
        )
        .await
        .unwrap();
    let start = Timestamp::parse("2026-10-01T00:00:00Z").unwrap();
    db.meta
        .projects()
        .create(
            &scope,
            NewProject {
                experiment: Some(ExperimentDataset {
                    dataset_id: created.id,
                    version: Some(1),
                }),
                start_time: Some(start),
                ..NewProject::named("exp")
            },
        )
        .await
        .unwrap();
    let summaries = datasets
        .summaries(&scope, &[created.id, second.id, elsewhere.id])
        .await
        .unwrap();
    assert_eq!(summaries.len(), 2);
    let summary = &summaries[&created.id];
    assert_eq!(summary.experiment_count, 1);
    assert_eq!(summary.last_experiment_start, Some(start));
    assert_eq!(summary.splits, ["base", "test", "train"]);
    assert_eq!(summaries[&second.id].experiment_count, 0);
    let read = datasets.get(&scope, created.id).await.unwrap().unwrap();
    assert_eq!(read.example_count, 2);
    assert_eq!(read.latest_version, 1);
    assert_eq!(read.modified_at, read.latest_version_at.unwrap());

    // A delete frees the name; the dataset is gone for every read.
    assert!(!datasets.delete(&other, created.id).await.unwrap());
    assert!(datasets.delete(&scope, created.id).await.unwrap());
    assert!(!datasets.delete(&scope, created.id).await.unwrap());
    assert_eq!(datasets.get(&scope, created.id).await.unwrap(), None);
    assert_eq!(
        datasets
            .resolve(&scope, created.id, &VersionRef::Latest)
            .await
            .unwrap(),
        None
    );
    datasets
        .create(&scope, dataset("qa-renamed"))
        .await
        .unwrap();
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn versions_resolve_by_number_time_and_tag() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let other = db.scope().await;
    let datasets = db.meta.datasets();
    let examples = db.meta.examples();
    let created = datasets.create(&scope, dataset("versions")).await.unwrap();
    let id = created.id;

    // Before any write, every read is of version 0.
    let empty = datasets
        .resolve(&scope, id, &VersionRef::Latest)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((empty.version, empty.latest), (0, true));

    let mut written = Vec::new();
    for _ in 0..3 {
        let versions = examples
            .write(
                &scope,
                vec![DatasetWrite {
                    dataset_id: id,
                    changes: vec![create(ExampleId::new_v7(), &[])],
                }],
            )
            .await
            .unwrap();
        written.push(versions[0].clone());
    }
    assert_eq!(
        written.iter().map(|v| v.version).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    // Version times are whole milliseconds and strictly increasing.
    for pair in written.windows(2) {
        assert!(pair[1].created_at.as_micros() - pair[0].created_at.as_micros() >= 1_000);
    }
    assert!(
        written
            .iter()
            .all(|v| v.created_at.as_micros() % 1_000 == 0)
    );

    let resolve = |at: VersionRef| {
        let datasets = db.meta.datasets();
        async move { datasets.resolve(&scope, id, &at).await.unwrap() }
    };
    let latest = resolve(VersionRef::Latest).await.unwrap();
    assert_eq!((latest.version, latest.latest), (3, true));
    let second = resolve(VersionRef::Number(2)).await.unwrap();
    assert_eq!((second.version, second.latest), (2, false));
    assert_eq!(resolve(VersionRef::Number(4)).await, None);
    // As of a time: the newest version at or before it.
    let at = written[1].created_at;
    assert_eq!(resolve(VersionRef::AsOf(at)).await.unwrap().version, 2);
    assert_eq!(
        resolve(VersionRef::AsOf(at.saturating_add_micros(999)))
            .await
            .unwrap()
            .version,
        2
    );
    assert_eq!(
        resolve(VersionRef::AsOf(at.saturating_add_micros(-1)))
            .await
            .unwrap()
            .version,
        1
    );
    assert_eq!(
        resolve(VersionRef::AsOf(Timestamp::UNIX_EPOCH))
            .await
            .unwrap()
            .version,
        0
    );
    assert_eq!(resolve(VersionRef::Tag("prod".to_owned())).await, None);
    assert_eq!(
        resolve(VersionRef::Tag("latest".to_owned()))
            .await
            .unwrap()
            .version,
        3
    );

    // Tags point at versions and move.
    let tagged = datasets
        .put_tag(&scope, id, "prod", 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (tagged.version, tagged.tags.clone()),
        (1, vec!["prod".to_owned()])
    );
    datasets
        .put_tag(&scope, id, "beta", 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        datasets.version(&scope, id, 1).await.unwrap().unwrap().tags,
        ["beta", "prod"]
    );
    datasets
        .put_tag(&scope, id, "prod", 3)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        resolve(VersionRef::Tag("prod".to_owned())).await.unwrap(),
        orrery_meta::ResolvedVersion {
            version: 3,
            latest: true
        }
    );
    assert_eq!(datasets.put_tag(&scope, id, "x", 9).await.unwrap(), None);
    assert_eq!(datasets.put_tag(&other, id, "x", 1).await.unwrap(), None);
    assert!(!datasets.delete_tag(&other, id, "prod").await.unwrap());

    // Versions list newest first, by offset or by cursor, and by tag.
    let all = datasets
        .versions_offset(&scope, id, None, 0, 100)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(all.iter().map(|v| v.version).collect::<Vec<_>>(), [3, 2, 1]);
    assert_eq!(all[0].tags, ["prod"]);
    assert_eq!(all[2].created_at, written[0].created_at);
    let found = datasets
        .versions_offset(&scope, id, Some("BET"), 0, 100)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.iter().map(|v| v.version).collect::<Vec<_>>(), [1]);
    let page = datasets
        .versions(&scope, id, 2, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(page.items.len(), 2);
    let rest = datasets
        .versions(&scope, id, 2, page.next_cursor.as_deref())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        rest.items.iter().map(|v| v.version).collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(rest.next_cursor, None);
    assert!(matches!(
        datasets.versions(&scope, id, 2, Some("nope")).await,
        Err(MetaError::InvalidCursor)
    ));
    assert_eq!(datasets.versions(&other, id, 2, None).await.unwrap(), None);
    assert_eq!(
        datasets
            .versions_offset(&other, id, None, 0, 10)
            .await
            .unwrap(),
        None
    );

    assert!(datasets.delete_tag(&scope, id, "prod").await.unwrap());
    assert!(!datasets.delete_tag(&scope, id, "prod").await.unwrap());
    db.drop().await;
}
