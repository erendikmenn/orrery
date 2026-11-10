//! F-18: feedback configs: a config survives its stored form, and a value
//! accepted by a config passes it again on re-check.

use arbitrary::Unstructured;
use orrery_core::feedback::Score;
use orrery_core::feedback_config::{FeedbackConfig, FeedbackKind, MAX_CATEGORIES, MAX_LABEL_LEN};
use serde_json::Value;

fn check(config: &FeedbackConfig, score: Option<Score>, value: Option<&Value>) {
    let accepted = config.check(score, value);
    // Stored and read back.
    let stored = config.to_json();
    let text = serde_json::to_string(&stored).unwrap();
    let again = FeedbackConfig::from_json(&orrery_core::json::parse(&text).unwrap())
        .unwrap_or_else(|err| panic!("{text}: {err}"));
    assert_eq!(&again, config, "{text}");
    assert_eq!(again.to_json(), stored);
    assert_eq!(accepted.is_ok(), again.check(score, value).is_ok());
    // The same verdict twice.
    assert_eq!(accepted.is_ok(), config.check(score, value).is_ok());
    if accepted.is_ok()
        && let (FeedbackKind::Continuous, Some(score)) = (config.kind, score)
    {
        let score = score.as_f64();
        assert!(config.min.is_none_or(|min| score >= min));
        assert!(config.max.is_none_or(|max| score <= max));
    }
}

pub fn run(data: &[u8]) {
    let mut u = Unstructured::new(data);
    let score = match u.int_in_range(0..=2_u8).unwrap_or(0) {
        0 => None,
        1 => Some(Score::Bool(u.arbitrary().unwrap_or(false))),
        _ => Some(Score::Number(u.arbitrary::<f64>().unwrap_or(0.0)))
            .filter(|score| score.as_f64().is_finite()),
    };
    let body = u.take_rest();
    let Ok(document) = orrery_ingest::json::parse(body) else { return };
    // `{"config": ..., "value": ...}`, or a config on its own.
    let (config, value) = match document.get("config") {
        Some(config) => (config, document.get("value")),
        None => (&document, None),
    };
    let Ok(config) = FeedbackConfig::from_json(config) else { return };
    assert!(config.categories.len() <= MAX_CATEGORIES);
    assert!(config.categories.iter().all(|c| {
        c.value.is_finite() && c.label.as_ref().is_none_or(|l| l.len() <= MAX_LABEL_LEN)
    }));
    if let (Some(min), Some(max)) = (config.min, config.max) {
        assert!(config.kind != FeedbackKind::Continuous || min < max);
    }
    check(&config, score, value);
    // Every category's value is accepted by its own config.
    if config.kind == FeedbackKind::Categorical {
        for category in &config.categories {
            let value = Value::from(category.value);
            let score = Some(Score::Number(category.value));
            config.check(score, Some(&value)).unwrap();
            if let Some(label) = &category.label {
                config.check(None, Some(&Value::String(label.clone()))).unwrap();
            }
        }
    }
}
