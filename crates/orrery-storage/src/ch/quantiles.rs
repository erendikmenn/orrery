//! Portable bounded quantile sampling (data-model section 13).

/// The full identity, with UUID network bytes and signed big-endian microseconds.
pub(super) const IDENTITY: &str = "concat(UUIDToNum({ws:UUID}), UUIDToNum(project_id), \
    UUIDToNum(trace_id), UUIDToNum(run_id), \
    unhex(leftPad(hex(toInt64(toUnixTimestamp64Micro(start_time))), 16, '0')))";

/// A quantile as the API answers it (data-model section 13): the NaN of an
/// empty sample is `None`, any other value is rounded to 1 µs, three decimals
/// of a millisecond, the resolution of stored time. ClickHouse interpolates in
/// binary64, which answers `582099.9999999999` where R7 is exactly 582100.
pub(super) fn answered(value: f64) -> Option<f64> {
    value.is_finite().then(|| (value * 1000.0).round() / 1000.0)
}

/// Sample membership is independent of partitioning and measurement value.
/// `metric` and `levels` are static SQL selected by the caller, never user input.
pub(super) fn aggregate(metric: &str, levels: &str) -> String {
    format!(
        "arrayReduce('{levels}', arrayMap(x -> x.3, {}))",
        sample(metric)
    )
}

fn sample(metric: &str) -> String {
    format!(
        "groupArraySortedIf(8192)(tuple(\
           SHA256(concat('orrery/quantile-sample/v1', char(0), '{metric}', char(0), sample_identity)), \
           sample_identity, ifNull({metric}, 0)), counted AND isNotNull({metric}))"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct SampleFingerprint {
        n: u64,
        first_identity: String,
        last_identity: String,
        membership_sha256: String,
    }

    #[test]
    fn an_answer_is_rounded_to_a_microsecond_and_keeps_an_empty_sample_null() {
        assert_eq!(answered(582_099.999_999_999_9), Some(582_100.0));
        assert_eq!(answered(0.009_000_000_000_000_001), Some(0.009));
        assert_eq!(answered(0.009_999_999_999_999_998), Some(0.01));
        assert_eq!(answered(29.8), Some(29.8));
        assert_eq!(answered(0.0), Some(0.0));
        // Half a microsecond away from zero, either way.
        assert_eq!(answered(0.5), Some(0.5));
        assert_eq!(answered(1.000_6), Some(1.001));
        assert_eq!(answered(1.000_4), Some(1.0));
        assert_eq!(answered(f64::NAN), None);
        assert_eq!(answered(f64::INFINITY), None);
    }

    #[tokio::test]
    #[ignore = "needs containers: just test-integration"]
    async fn bounded_membership_matches_independent_vectors() {
        let db = crate::testing::TestClickHouse::create().await;
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../docs/contracts/quantile-sampling-v1.json"
        ))
        .unwrap();
        for row in fixture["vectors"].as_array().unwrap() {
            for metric in ["latency_ms", "first_token_ms"] {
                for threads in [1, 4] {
                    let n = row["n"].as_u64().unwrap();
                    let chosen = sample(metric);
                    let sql = format!(
                        "SELECT toUInt64(length(chosen)) AS n, \
                           lower(hex(chosen[1].2)) AS first_identity, \
                           lower(hex(chosen[-1].2)) AS last_identity, \
                           lower(hex(SHA256(arrayStringConcat(arrayMap(x -> x.2, chosen))))) AS membership_sha256 \
                         FROM (SELECT {chosen} AS chosen FROM ( \
                           SELECT {IDENTITY} AS sample_identity, toUInt8(1) AS counted, \
                             toFloat64(number) AS latency_ms, toFloat64(number) AS first_token_ms, \
                             toUUID('0190f3a0-0000-7000-8000-000000000001') AS project_id, \
                             toUUID('00000000-0000-0000-0000-000000000002') AS trace_id, \
                             toUUID(concat('00000000-0000-0000-0000-', leftPad(hex(number + 3), 12, '0'))) AS run_id, \
                             fromUnixTimestamp64Micro(toInt64(1577836800000000 + number)) AS start_time \
                           FROM numbers({n}) ORDER BY number DESC))"
                    );
                    let got = db
                        .storage
                        .client
                        .query_raw(&sql)
                        .param("ws", "00000000-0000-0000-0000-000000000001")
                        .with_setting("max_threads", threads.to_string())
                        .fetch_one::<SampleFingerprint>()
                        .await
                        .unwrap();
                    assert_eq!(got.n, n.min(8192));
                    assert_eq!(got.first_identity, row[metric]["first_identity"]);
                    assert_eq!(got.last_identity, row[metric]["last_identity"]);
                    assert_eq!(got.membership_sha256, row[metric]["membership_sha256"]);
                }
            }
        }
        db.drop().await;
    }
}
