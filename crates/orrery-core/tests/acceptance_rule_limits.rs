//! LIM-043: sampling boundaries reject nonfinite values without clamping.
#![allow(clippy::unwrap_used)]
use orrery_core::ids::{RuleId, RunId};
use orrery_core::rule::{sampled, validate_sampling_rate};

#[test]
fn acceptance_sampling_rate_inclusive_bounds_refuse_nonfinite_and_wrong_side() {
    for rate in [f64::MIN_POSITIVE, 0.000_000_1, 1.0] {
        assert!(validate_sampling_rate(rate).is_ok());
    }
    assert!(sampled(RuleId::new_v7(), RunId::new_v7(), 1.0));
    for rate in [
        0.0,
        -f64::MIN_POSITIVE,
        1.000_000_1,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ] {
        let error = validate_sampling_rate(rate).unwrap_err();
        assert_eq!(error.field, "sampling_rate");
        assert!(!error.message.is_empty());
    }
}
