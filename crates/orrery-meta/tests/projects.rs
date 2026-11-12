//! Projects against a real Postgres.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
// Scenario tests read best as one block.
#![allow(clippy::too_many_lines)]

mod common;

use common::TestDb;
use orrery_core::ids::{DatasetId, ProjectId, WorkspaceScope};
use orrery_core::patch::Patch;
use orrery_core::time::Timestamp;
use orrery_meta::{
    DEFAULT_PROJECT_NAME, ExperimentDataset, MetaError, NewProject, PROJECT_DATASET_CONSTRAINT,
    PROJECT_ID_CONSTRAINT, PROJECT_NAME_CONSTRAINT, ProjectFilter, ProjectKind, ProjectUpdate,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => panic!("not an object"),
    }
}

/// A dataset with versions 1 and 2, created with plain SQL (datasets have
/// no repository yet).
async fn dataset(db: &TestDb, scope: &WorkspaceScope) -> DatasetId {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO datasets (workspace_id, name, latest_version) VALUES ($1, $2, 2) RETURNING id",
    )
    .bind(scope.workspace_id().as_uuid())
    .bind(format!("ds-{}", Uuid::new_v4().simple()))
    .fetch_one(db.pool())
    .await
    .unwrap();
    for version in [1_i64, 2] {
        sqlx::query(
            "INSERT INTO dataset_versions (dataset_id, version, workspace_id) VALUES ($1, $2, $3)",
        )
        .bind(id)
        .bind(version)
        .bind(scope.workspace_id().as_uuid())
        .execute(db.pool())
        .await
        .unwrap();
    }
    DatasetId::from_uuid(id)
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn every_workspace_has_a_default_project() {
    let db = TestDb::new().await;
    let workspace = db.workspace().await;
    let project = db
        .meta
        .projects()
        .get_by_name(&workspace.scope(), DEFAULT_PROJECT_NAME)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(project.workspace_id, workspace.id);
    assert_eq!(project.kind, ProjectKind::Tracing);
    assert!(project.extra.is_empty());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn projects_are_created_read_updated_and_deleted() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let projects = db.meta.projects();

    let start = Timestamp::parse("2026-10-27T10:00:00.123456Z").unwrap();
    let id = ProjectId::new_v7();
    let created = projects
        .create(
            &scope,
            NewProject {
                id: Some(id),
                name: "traces".to_owned(),
                description: Some("about".to_owned()),
                extra: object(json!({"metadata": {"team": "a\u{0}b"}})),
                start_time: Some(start),
                heartbeat_ttl_seconds: Some(300),
                ..NewProject::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(created.id, id);
    assert_eq!(created.workspace_id, scope.workspace_id());
    assert_eq!(created.start_time, start);
    assert_eq!(created.end_time, None);
    assert_eq!(created.heartbeat_ttl_seconds, Some(300));
    assert!(!created.is_experiment());
    // jsonb cannot hold NUL; it is replaced, not rejected.
    assert_eq!(
        Value::Object(created.extra.clone()),
        json!({"metadata": {"team": "a\u{FFFD}b"}})
    );
    assert_eq!(
        projects.get(&scope, id).await.unwrap(),
        Some(created.clone())
    );
    assert_eq!(
        projects.get_by_name(&scope, "traces").await.unwrap(),
        Some(created.clone())
    );

    // Merge patch: omitted fields stay, null clears, values set.
    let end = Timestamp::parse("2026-10-27T11:00:00Z").unwrap();
    let updated = projects
        .update(
            &scope,
            id,
            ProjectUpdate {
                name: Some("renamed".to_owned()),
                description: Patch::Clear,
                end_time: Patch::Set(end),
                ..ProjectUpdate::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.name, "renamed");
    assert_eq!(updated.description, None);
    assert_eq!(updated.end_time, Some(end));
    assert_eq!(updated.extra, created.extra);
    assert_eq!(updated.heartbeat_ttl_seconds, Some(300));
    assert!(updated.updated_at >= created.updated_at);
    let updated = projects
        .update(
            &scope,
            id,
            ProjectUpdate {
                extra: Some(object(json!({"metadata": {}}))),
                heartbeat_ttl_seconds: Patch::Clear,
                end_time: Patch::Clear,
                ..ProjectUpdate::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(Value::Object(updated.extra), json!({"metadata": {}}));
    assert_eq!(updated.heartbeat_ttl_seconds, None);
    assert_eq!(updated.end_time, None);
    assert_eq!(updated.name, "renamed");

    // Deleting frees the name; a deleted project is gone for reads and
    // writes.
    assert!(projects.delete(&scope, id).await.unwrap());
    assert!(!projects.delete(&scope, id).await.unwrap());
    assert_eq!(projects.get(&scope, id).await.unwrap(), None);
    assert_eq!(
        projects
            .update(&scope, id, ProjectUpdate::default())
            .await
            .unwrap(),
        None
    );
    let again = projects
        .create(&scope, NewProject::named("renamed"))
        .await
        .unwrap();
    assert_ne!(again.id, id);

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn names_and_ids_conflict_only_within_a_workspace() {
    let db = TestDb::new().await;
    let a = db.scope().await;
    let b = db.scope().await;
    let projects = db.meta.projects();

    let id = ProjectId::new_v7();
    let named = |name: &str| NewProject {
        id: Some(id),
        ..NewProject::named(name)
    };
    projects.create(&a, named("p")).await.unwrap();
    // The same id and name in another workspace.
    projects.create(&b, named("p")).await.unwrap();

    let err = projects
        .create(&a, NewProject::named("p"))
        .await
        .unwrap_err();
    assert!(err.violates(PROJECT_NAME_CONSTRAINT), "{err}");
    let err = projects.create(&a, named("q")).await.unwrap_err();
    assert!(err.violates(PROJECT_ID_CONSTRAINT), "{err}");
    let other = projects
        .create(&a, NewProject::named("other"))
        .await
        .unwrap();
    let err = projects
        .update(
            &a,
            other.id,
            ProjectUpdate {
                name: Some("p".to_owned()),
                ..ProjectUpdate::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, MetaError::Conflict { .. }), "{err}");
    let err = projects
        .create(
            &a,
            NewProject {
                heartbeat_ttl_seconds: Some(0),
                ..NewProject::named("zero ttl")
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, MetaError::Invalid { .. }), "{err}");

    // Workspace b cannot read, change or delete a's project.
    let in_b = projects.get(&b, id).await.unwrap().unwrap();
    assert_eq!(in_b.workspace_id, b.workspace_id());
    assert_eq!(projects.get(&b, other.id).await.unwrap(), None);
    assert_eq!(
        projects
            .update(&b, other.id, ProjectUpdate::default())
            .await
            .unwrap(),
        None
    );
    assert!(!projects.delete(&b, other.id).await.unwrap());
    assert!(projects.get(&a, other.id).await.unwrap().is_some());

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn experiments_reference_a_dataset_of_their_workspace() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let other = db.scope().await;
    let projects = db.meta.projects();
    let dataset_id = dataset(&db, &scope).await;

    let experiment = projects
        .create(
            &scope,
            NewProject {
                experiment: Some(ExperimentDataset {
                    dataset_id,
                    version: Some(1),
                }),
                ..NewProject::named("experiment")
            },
        )
        .await
        .unwrap();
    assert!(experiment.is_experiment());
    assert_eq!(experiment.reference_dataset_id, Some(dataset_id));
    assert_eq!(experiment.reference_dataset_version, Some(1));

    // The SDK later records the version it used.
    let updated = projects
        .update(
            &scope,
            experiment.id,
            ProjectUpdate {
                reference_dataset_version: Some(2),
                ..ProjectUpdate::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.reference_dataset_version, Some(2));

    // A version that does not exist, and another workspace's dataset.
    let err = projects
        .update(
            &scope,
            experiment.id,
            ProjectUpdate {
                reference_dataset_version: Some(3),
                ..ProjectUpdate::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, MetaError::MissingReference { .. }), "{err}");
    let err = projects
        .create(
            &other,
            NewProject {
                experiment: Some(ExperimentDataset {
                    dataset_id,
                    version: None,
                }),
                ..NewProject::named("foreign")
            },
        )
        .await
        .unwrap_err();
    assert!(err.violates(PROJECT_DATASET_CONSTRAINT), "{err}");

    let filter = ProjectFilter {
        reference_dataset_id: Some(dataset_id),
        ..ProjectFilter::default()
    };
    let page = projects.list(&scope, &filter, 10, None).await.unwrap();
    assert_eq!(page.items, [updated]);

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn lists_are_filtered_and_paginated_newest_first() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let projects = db.meta.projects();
    let dataset_id = dataset(&db, &scope).await;

    let mut created = Vec::new();
    for i in 0..5 {
        created.push(
            projects
                .create(&scope, NewProject::named(format!("Alpha {i}")))
                .await
                .unwrap(),
        );
    }
    let experiment = projects
        .create(
            &scope,
            NewProject {
                experiment: Some(ExperimentDataset {
                    dataset_id,
                    version: None,
                }),
                ..NewProject::named("beta experiment")
            },
        )
        .await
        .unwrap();
    let deleted = projects
        .create(&scope, NewProject::named("alpha deleted"))
        .await
        .unwrap();
    projects.delete(&scope, deleted.id).await.unwrap();
    // Another workspace's projects never show up.
    let other = db.scope().await;
    projects
        .create(&other, NewProject::named("alpha elsewhere"))
        .await
        .unwrap();

    let alpha = ProjectFilter {
        name_contains: Some("ALPHA".to_owned()),
        ..ProjectFilter::default()
    };
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = projects
            .list(&scope, &alpha, 2, cursor.as_deref())
            .await
            .unwrap();
        assert!(page.items.len() <= 2);
        seen.extend(page.items);
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    created.reverse();
    assert_eq!(seen, created);

    let experiments = projects
        .list(
            &scope,
            &ProjectFilter {
                kind: Some(ProjectKind::Experiment),
                ..ProjectFilter::default()
            },
            50,
            None,
        )
        .await
        .unwrap();
    assert_eq!(experiments.items, std::slice::from_ref(&experiment));
    assert_eq!(experiments.next_cursor, None);

    let everything = projects
        .list(&scope, &ProjectFilter::default(), 50, None)
        .await
        .unwrap();
    // The five, the experiment and the default project.
    assert_eq!(everything.items.len(), 7);
    assert_eq!(everything.items[0], experiment);

    let err = projects
        .list(&scope, &ProjectFilter::default(), 2, Some("bogus"))
        .await
        .unwrap_err();
    assert!(matches!(err, MetaError::InvalidCursor), "{err}");

    // LangSmith's filters and offset pages.
    let names = |items: &[orrery_meta::Project]| -> Vec<String> {
        items.iter().map(|p| p.name.clone()).collect()
    };
    let by_ids = ProjectFilter {
        ids: Some(vec![created[0].id, experiment.id, deleted.id]),
        ..ProjectFilter::default()
    };
    let page = projects.list_offset(&scope, &by_ids, 0, 10).await.unwrap();
    assert_eq!(names(&page), ["beta experiment", "Alpha 4"]);
    let exact = ProjectFilter {
        name: Some("Alpha 2".to_owned()),
        ..ProjectFilter::default()
    };
    let page = projects.list_offset(&scope, &exact, 0, 1).await.unwrap();
    assert_eq!(names(&page), ["Alpha 2"]);
    let free = ProjectFilter {
        reference_free: Some(true),
        ..ProjectFilter::default()
    };
    assert_eq!(
        projects
            .list_offset(&scope, &free, 0, 50)
            .await
            .unwrap()
            .len(),
        6
    );
    let not_free = ProjectFilter {
        reference_free: Some(false),
        ..ProjectFilter::default()
    };
    let page = projects
        .list_offset(&scope, &not_free, 0, 50)
        .await
        .unwrap();
    assert_eq!(names(&page), ["beta experiment"]);
    let mut offsets = Vec::new();
    for offset in (0..7).step_by(3) {
        offsets.extend(
            projects
                .list_offset(&scope, &alpha, offset, 3)
                .await
                .unwrap(),
        );
    }
    assert_eq!(offsets, created);
    assert!(
        projects
            .list_offset(&scope, &alpha, 99, 3)
            .await
            .unwrap()
            .is_empty()
    );

    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn metadata_filters_and_updates_keep_the_progress_key() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let projects = db.meta.projects();
    let tagged = projects
        .create(
            &scope,
            NewProject {
                extra: object(json!({
                    "metadata": {"team": "a", "dataset_version": "2026-10-27T00:00:00Z", "n": 1},
                    "__progress": {"num_examples": 3},
                })),
                ..NewProject::named("tagged")
            },
        )
        .await
        .unwrap();
    projects
        .create(
            &scope,
            NewProject {
                extra: object(json!({"metadata": {"team": "b"}})),
                ..NewProject::named("other")
            },
        )
        .await
        .unwrap();
    let matching = |metadata: Value| ProjectFilter {
        metadata: Some(object(metadata)),
        ..ProjectFilter::default()
    };
    for (metadata, expected) in [
        (json!({"team": "a"}), vec!["tagged"]),
        (json!({"team": "a", "n": 1}), vec!["tagged"]),
        (json!({"team": "a", "n": 2}), vec![]),
        (
            json!({"dataset_version": "2026-10-27T00:00:00Z"}),
            vec!["tagged"],
        ),
        (json!({}), vec!["other", "tagged", "default"]),
    ] {
        let page = projects
            .list_offset(&scope, &matching(metadata.clone()), 0, 50)
            .await
            .unwrap();
        let names: Vec<&str> = page.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, expected, "{metadata}");
    }

    // Replacing extra keeps the stored progress key and ignores a sent one.
    let updated = projects
        .update(
            &scope,
            tagged.id,
            ProjectUpdate {
                extra: Some(object(
                    json!({"metadata": {"team": "c"}, "__progress": {"x": 1}}),
                )),
                ..ProjectUpdate::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        Value::Object(updated.extra),
        json!({"metadata": {"team": "c"}, "__progress": {"num_examples": 3}})
    );
    // Setting metadata keeps every other key of extra.
    let updated = projects
        .update(
            &scope,
            tagged.id,
            ProjectUpdate {
                metadata: Some(object(json!({"team": "d\u{0}"}))),
                ..ProjectUpdate::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        Value::Object(updated.extra),
        json!({"metadata": {"team": "d\u{FFFD}"}, "__progress": {"num_examples": 3}})
    );
    // Without a stored progress key, none appears.
    let plain = projects
        .create(&scope, NewProject::named("plain"))
        .await
        .unwrap();
    let updated = projects
        .update(
            &scope,
            plain.id,
            ProjectUpdate {
                extra: Some(object(json!({"__progress": 1, "k": true}))),
                metadata: Some(object(json!({"m": 1}))),
                ..ProjectUpdate::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        Value::Object(updated.extra),
        json!({"k": true, "metadata": {"m": 1}})
    );
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn get_or_create_returns_one_project_under_concurrency() {
    let db = TestDb::new().await;
    let scope = db.scope().await;

    let calls = (0..16).map(|_| {
        let meta = db.meta.clone();
        tokio::spawn(async move { meta.projects().get_or_create(&scope, "busy").await })
    });
    let mut ids = Vec::new();
    for call in calls {
        ids.push(call.await.unwrap().unwrap().id);
    }
    ids.dedup();
    assert_eq!(ids.len(), 1, "{ids:?}");

    // An existing project, including the default one, is returned as is.
    let projects = db.meta.projects();
    let default = projects
        .get_by_name(&scope, DEFAULT_PROJECT_NAME)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        projects
            .get_or_create(&scope, DEFAULT_PROJECT_NAME)
            .await
            .unwrap(),
        default
    );
    // A deleted name is created again.
    projects.delete(&scope, ids[0]).await.unwrap();
    let recreated = projects.get_or_create(&scope, "busy").await.unwrap();
    assert_ne!(recreated.id, ids[0]);

    db.drop().await;
}

/// A dataset whose versions were created at `times` (version 1 first).
async fn dataset_at(db: &TestDb, scope: &WorkspaceScope, times: &[&str]) -> DatasetId {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO datasets (workspace_id, name, latest_version) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(scope.workspace_id().as_uuid())
    .bind(format!("ds-{}", Uuid::new_v4().simple()))
    .bind(i64::try_from(times.len()).unwrap())
    .fetch_one(db.pool())
    .await
    .unwrap();
    for (version, time) in (1_i64..).zip(times) {
        sqlx::query(
            "INSERT INTO dataset_versions (dataset_id, version, workspace_id, created_at) \
             VALUES ($1, $2, $3, $4::timestamptz)",
        )
        .bind(id)
        .bind(version)
        .bind(scope.workspace_id().as_uuid())
        .bind(*time)
        .execute(db.pool())
        .await
        .unwrap();
    }
    DatasetId::from_uuid(id)
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn experiments_record_and_re_resolve_their_dataset_version() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let projects = db.meta.projects();
    let dataset_id = dataset_at(
        &db,
        &scope,
        &["2026-10-28T10:00:00.123Z", "2026-10-28T11:00:00.456Z"],
    )
    .await;
    let experiment_on = |dataset_id, name: &str, extra: Value| NewProject {
        experiment: Some(ExperimentDataset {
            dataset_id,
            version: None,
        }),
        extra: object(extra),
        ..NewProject::named(name)
    };

    // Without a version, the dataset's latest one; none without versions.
    let experiment = projects
        .create(
            &scope,
            experiment_on(
                dataset_id,
                "e",
                json!({"__progress": {"num_examples": 2, "num_repetitions": 3}}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(experiment.reference_dataset_version, Some(2));
    assert_eq!(experiment.ended_at(), None);
    let empty = dataset_at(&db, &scope, &[]).await;
    let on_empty = projects
        .create(&scope, experiment_on(empty, "on empty", json!({})))
        .await
        .unwrap();
    assert_eq!(on_empty.reference_dataset_version, None);

    // The SDK's final PATCH: metadata.dataset_version (Python's
    // str(datetime) form) re-resolves the version and the end is marked,
    // keeping the progress hints.
    let ended = projects
        .update(
            &scope,
            experiment.id,
            ProjectUpdate {
                extra: Some(object(json!({"metadata": {
                    "dataset_version": "2026-10-28 10:30:00.000000+00:00",
                    "revision_id": null,
                }}))),
                mark_ended: true,
                ..ProjectUpdate::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ended.reference_dataset_version, Some(1));
    let ended_at = ended.ended_at().expect("the end is recorded");
    assert!(ended_at >= experiment.created_at, "{ended_at:?}");
    let progress = ended.progress().unwrap();
    assert_eq!(progress["num_examples"], json!(2));
    assert_eq!(progress["num_repetitions"], json!(3));
    assert_eq!(ended.metadata().unwrap()["revision_id"], Value::Null);

    // An exact version time (ISO 8601, as JS sends it) resolves to it; no
    // time, or one before the first version, changes nothing.
    for (version_text, expected) in [
        ("2026-10-28T11:00:00.456Z", 2),
        ("not a time", 2),
        ("2026-10-28T09:00:00Z", 2),
        ("2026-10-28T10:00:00.123Z", 1),
    ] {
        let updated = projects
            .update(
                &scope,
                experiment.id,
                ProjectUpdate {
                    metadata: Some(object(json!({"dataset_version": version_text}))),
                    ..ProjectUpdate::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            updated.reference_dataset_version,
            Some(expected),
            "{version_text}"
        );
        // The mark stays.
        assert_eq!(updated.ended_at(), Some(ended_at));
    }
    // An explicit version wins over the re-resolution.
    let explicit = projects
        .update(
            &scope,
            experiment.id,
            ProjectUpdate {
                metadata: Some(object(
                    json!({"dataset_version": "2026-10-28T10:00:00.123Z"}),
                )),
                reference_dataset_version: Some(2),
                ..ProjectUpdate::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(explicit.reference_dataset_version, Some(2));

    // A tracing project gets no end mark and no version.
    let tracing = projects
        .create(&scope, NewProject::named("tracing"))
        .await
        .unwrap();
    let updated = projects
        .update(
            &scope,
            tracing.id,
            ProjectUpdate {
                extra: Some(object(
                    json!({"metadata": {"dataset_version": "2026-10-28T11:00:00Z"}}),
                )),
                mark_ended: true,
                ..ProjectUpdate::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.reference_dataset_version, None);
    assert_eq!(updated.progress(), None);

    // A deleted dataset takes no new experiment; its experiments stay.
    sqlx::query("UPDATE datasets SET deleted_at = now() WHERE id = $1")
        .bind(dataset_id.as_uuid())
        .execute(db.pool())
        .await
        .unwrap();
    let err = projects
        .create(&scope, experiment_on(dataset_id, "late", json!({})))
        .await
        .unwrap_err();
    assert!(err.violates(PROJECT_DATASET_CONSTRAINT), "{err}");
    assert!(projects.get(&scope, experiment.id).await.unwrap().is_some());
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_name_resolves_to_the_project_that_had_it_at_the_time() {
    // Replay resolves a `session_name` as of the record's receive time
    // (data-model 8.4): a project renamed since is found by the name it had
    // then, even after another project took that name.
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let projects = db.meta.projects();
    let tick = async || {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let now = Timestamp::now();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        now
    };
    let rename = async |id, name: &str| {
        projects
            .update(
                &scope,
                id,
                ProjectUpdate {
                    name: Some(name.to_owned()),
                    ..ProjectUpdate::default()
                },
            )
            .await
            .unwrap()
            .unwrap()
    };

    let before = tick().await;
    let first = projects
        .create(&scope, NewProject::named("alpha"))
        .await
        .unwrap();
    let held = tick().await;
    rename(first.id, "beta").await;
    let renamed = tick().await;
    let second = projects
        .create(&scope, NewProject::named("alpha"))
        .await
        .unwrap();
    let reused = tick().await;
    // Writing the same name again is no rename.
    rename(first.id, "beta").await;

    let named = async |name: &str, at| projects.named_at(&scope, name, at).await.unwrap();
    // The name the first project had then, though the second has it now.
    assert_eq!(named("alpha", held).await, Some((first.id, true)));
    // The first project from its creation on: what a request that created
    // it meant, though it was received a moment before.
    assert_eq!(named("alpha", before).await, Some((first.id, true)));
    assert_eq!(named("alpha", reused).await, Some((second.id, true)));
    // Nobody had `beta` before the rename gave it to the first project.
    assert_eq!(named("beta", held).await, None);
    assert_eq!(named("beta", renamed).await, Some((first.id, true)));
    assert_eq!(named("beta", reused).await, Some((first.id, true)));
    assert_eq!(named("gamma", reused).await, None);

    // Deleted since: still the project meant, no longer live.
    assert!(projects.delete(&scope, first.id).await.unwrap());
    assert_eq!(named("alpha", held).await, Some((first.id, false)));
    assert_eq!(named("alpha", reused).await, Some((second.id, true)));
    db.drop().await;
}
