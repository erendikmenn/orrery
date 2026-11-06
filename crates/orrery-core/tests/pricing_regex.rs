//! Regex syntax conformance is distinct from an independent portable oracle.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
use orrery_core::pricing::{PatternError, compile_pattern};

#[test]
fn published_regex_dialect_vectors_match() {
    let vectors: serde_json::Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/pricing-regex-vectors.json"
    ))
    .unwrap();
    for row in vectors["match"].as_array().unwrap() {
        let pattern = row["pattern"].as_str().unwrap();
        let text = row["text"].as_str().unwrap();
        assert_eq!(
            compile_pattern(pattern).unwrap().is_match(text),
            row["expected"].as_bool().unwrap(),
            "{pattern:?} on {text:?}"
        );
    }
    for pattern in vectors["reject"].as_array().unwrap() {
        assert_eq!(
            compile_pattern(pattern.as_str().unwrap()).err(),
            Some(PatternError::Invalid)
        );
    }
}

#[test]
fn compiled_size_boundary_rejects_valid_but_expensive_patterns() {
    // Probe the engine's boundary without freezing its private byte accounting.
    let mut lo = 1;
    let mut hi = 1000;
    assert!(compile_pattern(r"\w{1}").is_ok());
    assert_eq!(
        compile_pattern(r"\w{1000}").err(),
        Some(PatternError::Invalid)
    );
    while hi - lo > 1 {
        let mid = i32::midpoint(lo, hi);
        if compile_pattern(&format!(r"\w{{{mid}}}")).is_ok() {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    assert!(compile_pattern(&format!(r"\w{{{lo}}}")).is_ok());
    let rejected = format!(r"\w{{{hi}}}");
    assert_eq!(
        compile_pattern(&rejected).err(),
        Some(PatternError::Invalid)
    );
    assert!(
        regex::RegexBuilder::new(&rejected)
            .size_limit(1024 * 1024)
            .build()
            .is_ok()
    );
}
