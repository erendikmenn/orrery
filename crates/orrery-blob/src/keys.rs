//! Blob key layout (`docs/contracts/data-model.md` section 8.3).
//!
//! Every key starts with its kind and the workspace id, so a tenant's
//! blobs can be listed and deleted by prefix and a key can be checked
//! against the caller's workspace before it is read ([`workspace_of`]).
//! Dates are UTC: a run's blobs use the date of its identity `start_time`
//! (the run's ClickHouse partition month), archive segments the hour they
//! were received.

use chrono::{Datelike as _, Timelike as _};
use orrery_core::ids::{DatasetId, EventId, ExampleId, WorkspaceId, WorkspaceScope};
use orrery_core::run::{PayloadField, RunIdentity};
use orrery_core::time::Timestamp;
use uuid::Uuid;

/// The kind segment of run payload keys.
pub const PAYLOADS: &str = "payloads";
/// The kind segment of run attachment keys.
pub const ATTACHMENTS: &str = "attachments";
/// The kind segment of example payload and attachment keys.
pub const EXAMPLES: &str = "examples";
/// The kind segment of raw archive segments (followed by the format
/// version).
pub const ARCHIVE: &str = "archive";
/// The archive format version in archive keys.
pub const ARCHIVE_VERSION: &str = "v1";
/// The kind segment of tombstones (followed by the format version).
pub const TOMBSTONES: &str = "tombstones";
/// The tombstone format version in tombstone keys.
pub const TOMBSTONE_VERSION: &str = "v1";
/// The kind segment of workspace erasure markers (followed by the
/// format version): outside every workspace's prefixes.
pub const ERASURES: &str = "erasures";
/// The kind segment of payloads a replay into fresh tables wrote (never a
/// key the live tables point to).
pub const REPLAYS: &str = "replays";

/// A payload field of a dataset example.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExampleField {
    /// The example's inputs.
    Inputs,
    /// The example's reference outputs.
    Outputs,
}

impl ExampleField {
    /// The field name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inputs => "inputs",
            Self::Outputs => "outputs",
        }
    }
}

fn date_path(at: Timestamp) -> String {
    let at = at.to_datetime();
    format!("{:04}/{:02}/{:02}", at.year(), at.month(), at.day())
}

/// `payloads/{workspace}/{yyyy}/{mm}/{dd}/{run}/{event}/{field}.json.zst`
pub fn payload_key(identity: &RunIdentity, event_id: EventId, field: PayloadField) -> String {
    format!(
        "{PAYLOADS}/{}/{}/{}/{}/{}.json.zst",
        identity.workspace_id,
        date_path(identity.start_time),
        identity.run_id,
        event_id,
        field.as_str()
    )
}

/// `replays/{replay}/payloads/{workspace}/{yyyy}/{mm}/{dd}/{run}/{event}/{field}.json.zst`
pub fn replay_payload_key(
    replay: Uuid,
    identity: &RunIdentity,
    event_id: EventId,
    field: PayloadField,
) -> String {
    format!(
        "{REPLAYS}/{}/{}",
        replay.as_hyphenated(),
        payload_key(identity, event_id, field)
    )
}

/// The live payload key of a key under a fresh replay
/// (`replays/{replay}/payloads/...`); `key` itself when it is not one.
pub fn live_payload_key(key: &str) -> &str {
    key.strip_prefix(REPLAYS)
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(|rest| rest.split_once('/'))
        .filter(|(_, tail)| tail.starts_with(PAYLOADS))
        .map_or(key, |(_, tail)| tail)
}

/// `attachments/{workspace}/{yyyy}/{mm}/{dd}/{run}/{event}/{part_index}`
pub fn attachment_key(identity: &RunIdentity, event_id: EventId, part_index: u32) -> String {
    format!(
        "{ATTACHMENTS}/{}/{}/{}/{}/{part_index}",
        identity.workspace_id,
        date_path(identity.start_time),
        identity.run_id,
        event_id
    )
}

/// `examples/{workspace}/{dataset}/{example}/{upload}/{field}.json.zst`.
///
/// `upload` is a fresh id of the write request: its blobs are written
/// before the request is assigned its dataset version (when it commits),
/// so they cannot be keyed by the version.
pub fn example_payload_key(
    scope: &WorkspaceScope,
    dataset_id: DatasetId,
    example_id: ExampleId,
    upload: Uuid,
    field: ExampleField,
) -> String {
    format!(
        "{EXAMPLES}/{}/{dataset_id}/{example_id}/{}/{}.json.zst",
        scope.workspace_id(),
        upload.as_hyphenated(),
        field.as_str()
    )
}

/// `examples/{workspace}/{dataset}/{example}/{upload}/attachments/{part_index}`
pub fn example_attachment_key(
    scope: &WorkspaceScope,
    dataset_id: DatasetId,
    example_id: ExampleId,
    upload: Uuid,
    part_index: u32,
) -> String {
    format!(
        "{EXAMPLES}/{}/{dataset_id}/{example_id}/{}/attachments/{part_index}",
        scope.workspace_id(),
        upload.as_hyphenated()
    )
}

/// `archive/v1/{workspace}/{yyyy}/{mm}/{dd}/{hh}/{node}-{segment}.seg.zst`
pub fn archive_segment_key(
    workspace_id: WorkspaceId,
    received_at: Timestamp,
    node: &str,
    segment_id: Uuid,
) -> String {
    let hour = received_at.to_datetime().hour();
    format!(
        "{ARCHIVE}/{ARCHIVE_VERSION}/{workspace_id}/{}/{hour:02}/{node}-{}.seg.zst",
        date_path(received_at),
        segment_id.as_hyphenated()
    )
}

/// `tombstones/v1/{workspace}/{kind}-{uuid}.json`
pub fn tombstone_key(workspace_id: WorkspaceId, kind: &str, id: Uuid) -> String {
    format!(
        "{TOMBSTONES}/{TOMBSTONE_VERSION}/{workspace_id}/{kind}-{}.json",
        id.as_hyphenated()
    )
}

/// `erasures/v1/{workspace}.json`
pub fn erasure_key(workspace_id: WorkspaceId) -> String {
    format!("{ERASURES}/v1/{workspace_id}.json")
}

/// The workspace a key belongs to, if it is a key of a known kind.
pub fn workspace_of(key: &str) -> Option<WorkspaceId> {
    let mut segments = key.split('/');
    let workspace = match segments.next()? {
        PAYLOADS | ATTACHMENTS | EXAMPLES => segments.next()?,
        ARCHIVE => {
            if segments.next()? != ARCHIVE_VERSION {
                return None;
            }
            segments.next()?
        }
        TOMBSTONES => {
            if segments.next()? != TOMBSTONE_VERSION {
                return None;
            }
            segments.next()?
        }
        REPLAYS => {
            segments.next()?;
            if segments.next()? != PAYLOADS {
                return None;
            }
            segments.next()?
        }
        _ => return None,
    };
    // Only the canonical hyphenated form, so one workspace has one prefix.
    let id = Uuid::try_parse(workspace).ok()?;
    (id.as_hyphenated().to_string() == workspace).then(|| WorkspaceId::from_uuid(id))
}

/// Whether `key` is the key of a run or example attachment.
pub fn is_attachment(key: &str) -> bool {
    let segments: Vec<&str> = key.split('/').collect();
    match segments.first().copied() {
        Some(ATTACHMENTS) => segments.len() == 8,
        Some(EXAMPLES) => segments.len() == 7 && segments.get(5) == Some(&"attachments"),
        _ => false,
    }
}

/// Whether `key` belongs to the workspace of `scope`.
pub fn belongs_to(key: &str, scope: &WorkspaceScope) -> bool {
    workspace_of(key) == Some(scope.workspace_id())
}

/// Whether `key` is the key of an example payload or attachment of the
/// workspace of `scope`.
pub fn is_example_blob(key: &str, scope: &WorkspaceScope) -> bool {
    key.split('/').next() == Some(EXAMPLES) && belongs_to(key, scope)
}

#[cfg(test)]
mod tests {
    use orrery_core::ids::{ProjectId, TraceId};

    use super::*;

    fn identity() -> RunIdentity {
        RunIdentity {
            workspace_id: "01a17e76-9c64-738e-9cc4-e33934b7a2de".parse().unwrap(),
            project_id: ProjectId::new_v7(),
            trace_id: TraceId::new_v7(),
            run_id: "01a17e76-0000-7000-8000-000000000001".parse().unwrap(),
            start_time: Timestamp::parse("2026-03-04T05:06:07.123456Z").unwrap(),
        }
    }

    #[test]
    fn a_replay_key_names_its_live_payload_key() {
        let live = "payloads/ws/2026/01/01/r/e/inputs.json.zst";
        assert_eq!(live_payload_key(live), live);
        assert_eq!(
            live_payload_key(&format!(
                "replays/11111111-1111-1111-1111-111111111111/{live}"
            )),
            live
        );
        // Only payloads have replay copies.
        let other = "replays/x/attachments/ws/y";
        assert_eq!(live_payload_key(other), other);
    }

    #[test]
    fn replayed_payload_keys_belong_to_their_workspace() {
        let id = RunIdentity {
            workspace_id: WorkspaceId::new_v7(),
            project_id: orrery_core::ids::ProjectId::new_v7(),
            trace_id: orrery_core::ids::TraceId::new_v7(),
            run_id: orrery_core::ids::RunId::new_v7(),
            start_time: Timestamp::from_micros(1_700_000_000_000_000),
        };
        let event = EventId::derive(orrery_core::ids::RequestId::new_v7(), 0);
        let replay = Uuid::now_v7();
        let key = replay_payload_key(replay, &id, event, PayloadField::Inputs);
        assert!(key.starts_with(&format!("replays/{replay}/payloads/{}", id.workspace_id)));
        assert_eq!(workspace_of(&key), Some(id.workspace_id));
        assert_eq!(workspace_of("replays/x/other/y"), None);
    }

    #[test]
    fn run_keys_follow_the_layout() {
        let event: EventId = "01a17e76-0000-7000-8000-000000000002".parse().unwrap();
        assert_eq!(
            payload_key(&identity(), event, PayloadField::Outputs),
            "payloads/01a17e76-9c64-738e-9cc4-e33934b7a2de/2026/03/04/\
             01a17e76-0000-7000-8000-000000000001/01a17e76-0000-7000-8000-000000000002/\
             outputs.json.zst"
        );
        assert_eq!(
            attachment_key(&identity(), event, 3),
            "attachments/01a17e76-9c64-738e-9cc4-e33934b7a2de/2026/03/04/\
             01a17e76-0000-7000-8000-000000000001/01a17e76-0000-7000-8000-000000000002/3"
        );
    }

    #[test]
    fn example_and_archive_keys_follow_the_layout() {
        let scope = WorkspaceScope::new(identity().workspace_id);
        let dataset: DatasetId = "01a17e76-0000-7000-8000-00000000000d".parse().unwrap();
        let example: ExampleId = "01a17e76-0000-7000-8000-00000000000e".parse().unwrap();
        let upload = Uuid::parse_str("01a17e76-0000-7000-8000-00000000000f").unwrap();
        assert_eq!(
            example_payload_key(&scope, dataset, example, upload, ExampleField::Inputs),
            "examples/01a17e76-9c64-738e-9cc4-e33934b7a2de/01a17e76-0000-7000-8000-00000000000d/\
             01a17e76-0000-7000-8000-00000000000e/01a17e76-0000-7000-8000-00000000000f/\
             inputs.json.zst"
        );
        assert_eq!(
            example_attachment_key(&scope, dataset, example, upload, 0),
            "examples/01a17e76-9c64-738e-9cc4-e33934b7a2de/01a17e76-0000-7000-8000-00000000000d/\
             01a17e76-0000-7000-8000-00000000000e/01a17e76-0000-7000-8000-00000000000f/\
             attachments/0"
        );
        assert!(is_example_blob(
            &example_payload_key(&scope, dataset, example, upload, ExampleField::Outputs),
            &scope
        ));
        assert!(!is_example_blob(
            &example_payload_key(&scope, dataset, example, upload, ExampleField::Outputs),
            &WorkspaceScope::new(WorkspaceId::new_v7())
        ));
        assert!(!is_example_blob(
            &attachment_key(&identity(), EventId::new_v7(), 0),
            &scope
        ));
        let segment = Uuid::parse_str("01a17e76-0000-7000-8000-0000000000ff").unwrap();
        assert_eq!(
            archive_segment_key(
                scope.workspace_id(),
                Timestamp::parse("2026-10-27T17:44:24Z").unwrap(),
                "node-1",
                segment
            ),
            "archive/v1/01a17e76-9c64-738e-9cc4-e33934b7a2de/2026/10/27/17/\
             node-1-01a17e76-0000-7000-8000-0000000000ff.seg.zst"
        );
    }

    #[test]
    fn keys_name_their_workspace() {
        let id = identity();
        let scope = WorkspaceScope::new(id.workspace_id);
        let other = WorkspaceScope::new(WorkspaceId::new_v7());
        let event = EventId::new_v7();
        let keys = [
            payload_key(&id, event, PayloadField::Inputs),
            attachment_key(&id, event, 0),
            example_payload_key(
                &scope,
                DatasetId::new_v7(),
                ExampleId::new_v7(),
                Uuid::now_v7(),
                ExampleField::Outputs,
            ),
            archive_segment_key(id.workspace_id, Timestamp::now(), "n", Uuid::now_v7()),
        ];
        let attachments = [false, true, false, false];
        assert!(is_attachment(&example_attachment_key(
            &scope,
            DatasetId::new_v7(),
            ExampleId::new_v7(),
            Uuid::now_v7(),
            0
        )));
        for (key, attachment) in keys.iter().zip(attachments) {
            assert_eq!(is_attachment(key), attachment, "{key}");
        }
        assert!(!is_attachment("attachments/x"));
        for key in &keys {
            assert_eq!(workspace_of(key), Some(id.workspace_id), "{key}");
            assert!(belongs_to(key, &scope));
            assert!(!belongs_to(key, &other));
        }
        let ws = id.workspace_id.to_string();
        for key in [
            String::new(),
            format!("other/{ws}/x"),
            format!("archive/v2/{ws}/x"),
            "payloads/not-a-uuid/x".to_owned(),
            format!("payloads/{}/x", ws.to_uppercase()),
            format!("payloads/{}/x", ws.replace('-', "")),
            "payloads".to_owned(),
        ] {
            assert_eq!(workspace_of(&key), None, "{key}");
        }
    }

    #[test]
    fn only_the_two_attachment_layouts_count() {
        assert!(is_attachment("examples/w/datasets/d/e/attachments/u"));
        assert!(!is_attachment("examples/w/datasets/d/e/other/u"));
        assert!(!is_attachment("examples/w/datasets/d/e/attachments"));
        assert!(is_attachment("attachments/w/2026/03/04/r/e/3"));
    }
}
