//! `GET /langsmith/info` (`docs/contracts/langsmith-compat.md` section 3).
//!
//! The SDKs read it once per client and steer batching, compression,
//! feedback batching and the dataset endpoints by it. Python caches a
//! failed read forever (and then falls back to legacy endpoints), so it
//! needs no authentication and no database, is never answered with 429 or
//! 503, and is served by every role.

use axum::Json;
use serde_json::{Value, json};

/// The LangSmith server API level orrery emulates: at least 0.8.10 (so
/// Python batches feedback into multipart) and below 0.16.0 (so the SDKs
/// keep to the classic endpoints instead of the v2 resources).
pub const LANGSMITH_API_VERSION: &str = "0.15.0";

/// The `/info` payload.
pub fn info_payload() -> Value {
    json!({
        "version": LANGSMITH_API_VERSION,
        "license_expiration_time": null,
        "batch_ingest_config": {
            "use_multipart_endpoint": true,
            "size_limit": 100,
            "size_limit_bytes": 20_971_520,
            "scale_up_nthreads_limit": 16,
            "scale_up_qsize_trigger": 1000,
            "scale_down_nempty_trigger": 4,
        },
        "instance_flags": {
            "zstd_compression_enabled": true,
            "gzip_body_enabled": true,
            "dataset_examples_multipart_enabled": true,
            "examples_multipart_enabled": false,
            "ch_query_enabled": true,
            "sdb_query_enabled": false,
        },
        "orrery": {"version": env!("CARGO_PKG_VERSION")},
    })
}

/// `GET /langsmith/info`.
pub async fn info() -> Json<Value> {
    Json(info_payload())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_payload_is_exactly_the_contract() {
        let payload = info_payload();
        let expected: Value = serde_json::from_str(
            r#"{
              "version": "0.15.0",
              "license_expiration_time": null,
              "batch_ingest_config": {
                "use_multipart_endpoint": true,
                "size_limit": 100,
                "size_limit_bytes": 20971520,
                "scale_up_nthreads_limit": 16,
                "scale_up_qsize_trigger": 1000,
                "scale_down_nempty_trigger": 4
              },
              "instance_flags": {
                "zstd_compression_enabled": true,
                "gzip_body_enabled": true,
                "dataset_examples_multipart_enabled": true,
                "examples_multipart_enabled": false,
                "ch_query_enabled": true,
                "sdb_query_enabled": false
              },
              "orrery": {"version": "0.1.0"}
            }"#,
        )
        .unwrap();
        let mut expected = expected;
        expected["orrery"]["version"] = Value::from(env!("CARGO_PKG_VERSION"));
        assert_eq!(payload, expected);
    }
}
