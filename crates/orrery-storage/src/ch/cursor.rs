//! Opaque pagination cursors: `<kind>.<base64url of a JSON position>`.
//!
//! The kind names the list and order a cursor belongs to, so a cursor of
//! one query is refused by another. Cursors carry only positions (sort
//! values and ids), never filters, and are not secret.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::StorageError;

/// Encodes `position` as a cursor of `kind`.
pub(crate) fn encode<T: Serialize>(kind: &str, position: &T) -> String {
    // Serializing plain data to JSON cannot fail.
    let json = serde_json::to_vec(position).unwrap_or_default();
    format!("{kind}.{}", URL_SAFE_NO_PAD.encode(json))
}

/// Decodes a cursor of `kind`.
pub(crate) fn decode<T: DeserializeOwned>(kind: &str, cursor: &str) -> Result<T, StorageError> {
    let encoded = cursor
        .strip_prefix(kind)
        .and_then(|rest| rest.strip_prefix('.'))
        .ok_or(StorageError::InvalidCursor)?;
    let json = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| StorageError::InvalidCursor)?;
    serde_json::from_slice(&json).map_err(|_| StorageError::InvalidCursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_round_trip_and_reject_other_kinds() {
        let cursor = encode("fb1", &(42_i64, "x".to_owned()));
        assert!(cursor.starts_with("fb1."));
        assert_eq!(
            decode::<(i64, String)>("fb1", &cursor).unwrap(),
            (42, "x".to_owned())
        );
        assert!(matches!(
            decode::<(i64, String)>("runs1", &cursor),
            Err(StorageError::InvalidCursor)
        ));
        for bad in ["", "fb1", "fb1.", "fb1.!!!", "fb1x.e30", "fb1.e30"] {
            assert!(decode::<(i64, String)>("fb1", bad).is_err(), "{bad}");
        }
    }
}
