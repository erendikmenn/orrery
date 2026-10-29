//! Published independent Python hashlib/IEEE-754 vectors for sampling v1.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
use orrery_core::rule::sampled;

#[test]
fn published_sampling_vectors_preserve_binary64_thresholds() {
    let vectors: serde_json::Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/rule-sampling-v1.json"
    ))
    .unwrap();
    for row in vectors.as_array().unwrap() {
        let rule = row["rule_id"].as_str().unwrap().parse().unwrap();
        let run = row["run_id"].as_str().unwrap().parse().unwrap();
        assert!(!sampled(rule, run, row["below"].as_f64().unwrap()));
        assert!(!sampled(rule, run, row["fraction"].as_f64().unwrap()));
        assert!(sampled(rule, run, row["above"].as_f64().unwrap()));
        assert!(!sampled(rule, run, 0.0));
        assert!(sampled(rule, run, 1.0));
    }
}
