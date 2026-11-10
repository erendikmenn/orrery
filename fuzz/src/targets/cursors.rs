//! F-19: hostile cursors are 400-class errors, valid ones round trip.

use arbitrary::Unstructured;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use orrery_core::error::{ErrorCode, HasErrorCode as _};
use orrery_core::page::{MAX_CURSOR_LEN, validate_cursor};
use orrery_core::query::{RunSort, SortDirection, SortField};
use orrery_meta::{MetaError, cursor::Cursor};
use orrery_storage::{StorageError, fuzzing};

const SORTS: [SortField; 5] = [
    SortField::StartTime,
    SortField::LatencyMs,
    SortField::TotalTokens,
    SortField::TotalCost,
    SortField::Name,
];

fn check(cursor: &str, sort: RunSort) {
    let valid_length = validate_cursor(Some(cursor)).is_ok();
    assert_eq!(valid_length, !cursor.is_empty() && cursor.len() <= MAX_CURSOR_LEN);

    match Cursor::decode(cursor) {
        Ok(position) => {
            assert!(valid_length);
            assert!(position.created_at.is_storable());
            let text = position.encode();
            assert_eq!(Cursor::decode(&text).ok(), Some(position));
        }
        Err(err) => {
            assert!(matches!(err, MetaError::InvalidCursor), "{err:?}");
            assert_eq!(err.error_code(), ErrorCode::InvalidRequest);
        }
    }

    for (kind, outcome) in fuzzing::cursors(cursor, sort) {
        match outcome {
            Ok(text) => {
                assert!(text.starts_with(kind), "{text} / {kind}");
                // Encoding what was decoded is a fixed point.
                let again = fuzzing::cursors(&text, sort);
                let same = again.iter().find(|(other, _)| *other == kind).unwrap();
                assert_eq!(same.1.as_deref().ok(), Some(text.as_str()), "{kind}");
            }
            Err(err) => {
                assert!(matches!(err, StorageError::InvalidCursor), "{kind}: {err:?}");
                assert_eq!(err.error_code(), ErrorCode::InvalidRequest);
            }
        }
    }
}

pub fn run(data: &[u8]) {
    let mut u = Unstructured::new(data);
    let field = *u.choose(&SORTS).unwrap_or(&SortField::StartTime);
    let direction = if u.arbitrary::<bool>().unwrap_or(false) {
        SortDirection::Asc
    } else {
        SortDirection::Desc
    };
    let sort = RunSort { field, direction };
    let rest = u.take_rest();
    check(&String::from_utf8_lossy(rest), sort);
    // The payload of a cursor of every kind, so mutations reach the JSON
    // position past the base64 layer.
    let payload = URL_SAFE_NO_PAD.encode(rest);
    for kind in ["runs2", "runs1", "fb1", "cmp1", "threads1", "turns2", "turns1"] {
        check(&format!("{kind}.{payload}"), sort);
    }
    check(&payload, sort);
}
