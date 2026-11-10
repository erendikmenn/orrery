//! Feedback configs (`docs/contracts/data-model.md` section 10): how the
//! feedback of one key is interpreted, and which scores and values it
//! accepts.
//!
//! A config is continuous (a score scale with optional bounds and labeled
//! points), categorical (a fixed set of scored categories) or freeform
//! (anything). The rules follow LangSmith's: a continuous config's `min`
//! is below its `max` and its labeled points lie within them; a
//! categorical config has at least two categories with distinct values and
//! labels and no bounds; a freeform config has neither. Feedback on a key
//! with a config must fit it ([`FeedbackConfig::check`]).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::ValidationError;
use crate::feedback::Score;

/// The most categories one config may hold.
pub const MAX_CATEGORIES: usize = 100;
/// The longest category label.
pub const MAX_LABEL_LEN: usize = 256;

/// How the feedback of a key is interpreted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackKind {
    /// A numeric score within optional bounds.
    Continuous,
    /// One of a fixed set of scored categories.
    Categorical,
    /// Free text or any value.
    Freeform,
}

impl FeedbackKind {
    /// The stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Continuous => "continuous",
            Self::Categorical => "categorical",
            Self::Freeform => "freeform",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        [Self::Continuous, Self::Categorical, Self::Freeform]
            .into_iter()
            .find(|kind| kind.as_str() == name)
    }
}

/// A category of a categorical config, or a labeled point of a continuous
/// scale.
#[derive(Clone, Debug, PartialEq)]
pub struct FeedbackCategory {
    /// The score it stands for.
    pub value: f64,
    /// What reviewers see.
    pub label: Option<String>,
}

/// A validated feedback config. Categories are kept sorted by value, so
/// two configs that list the same categories in another order are equal.
#[derive(Clone, Debug, PartialEq)]
pub struct FeedbackConfig {
    /// The kind.
    pub kind: FeedbackKind,
    /// The lowest score (continuous only).
    pub min: Option<f64>,
    /// The highest score (continuous only).
    pub max: Option<f64>,
    /// The categories (categorical) or labeled points (continuous).
    pub categories: Vec<FeedbackCategory>,
}

fn number(object: &Map<String, Value>, field: &str) -> Result<Option<f64>, ValidationError> {
    match object.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_f64()
            .filter(|n| n.is_finite())
            // -0 is 0: categories compare by total order.
            .map(|n| Some(n + 0.0))
            .ok_or_else(|| ValidationError::new(field, "must be a finite number")),
        Some(_) => Err(ValidationError::new(field, "must be a number")),
    }
}

fn category(value: &Value, index: usize) -> Result<FeedbackCategory, ValidationError> {
    let field = format!("categories[{index}]");
    let Value::Object(object) = value else {
        return Err(ValidationError::new(field, "must be an object"));
    };
    let score = number(object, "value")
        .map_err(|e| e.within(&field))?
        .ok_or_else(|| ValidationError::new(format!("{field}.value"), "is required"))?;
    let label = match object.get("label") {
        None | Some(Value::Null) => None,
        Some(Value::String(label))
            if !label.is_empty() && label.len() <= MAX_LABEL_LEN && !label.contains('\0') =>
        {
            Some(label.clone())
        }
        Some(_) => {
            return Err(ValidationError::new(
                format!("{field}.label"),
                format!("must be a string of 1 to {MAX_LABEL_LEN} bytes without NUL characters"),
            ));
        }
    };
    Ok(FeedbackCategory {
        value: score,
        label,
    })
}

/// The categories of `object`, sorted by value; distinct values and
/// labels.
fn categories(object: &Map<String, Value>) -> Result<Vec<FeedbackCategory>, ValidationError> {
    let list = match object.get("categories") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(list)) => list,
        Some(_) => return Err(ValidationError::new("categories", "must be an array")),
    };
    if list.len() > MAX_CATEGORIES {
        return Err(ValidationError::new(
            "categories",
            format!("at most {MAX_CATEGORIES} categories"),
        ));
    }
    let mut parsed = list
        .iter()
        .enumerate()
        .map(|(index, value)| category(value, index))
        .collect::<Result<Vec<_>, _>>()?;
    parsed.sort_by(|a, b| a.value.total_cmp(&b.value));
    let duplicate_value = parsed
        .windows(2)
        .any(|pair| matches!(pair, [a, b] if a.value.total_cmp(&b.value).is_eq()));
    let mut labels: Vec<&str> = parsed.iter().filter_map(|c| c.label.as_deref()).collect();
    labels.sort_unstable();
    let duplicate_label = labels
        .windows(2)
        .any(|pair| matches!(pair, [a, b] if a == b));
    if duplicate_value || duplicate_label {
        return Err(ValidationError::new(
            "categories",
            "values and labels must be distinct",
        ));
    }
    Ok(parsed)
}

impl FeedbackConfig {
    /// Parses and validates a config object
    /// (`{"type", "min", "max", "categories": [{"value", "label"}]}`).
    /// Keys it does not know are ignored.
    pub fn from_json(value: &Value) -> Result<Self, ValidationError> {
        let Value::Object(object) = value else {
            return Err(ValidationError::new("", "must be an object"));
        };
        let kind = match object.get("type") {
            Some(Value::String(name)) => FeedbackKind::parse(name),
            _ => None,
        }
        .ok_or_else(|| {
            ValidationError::new("type", "must be continuous, categorical or freeform")
        })?;
        let min = number(object, "min")?;
        let max = number(object, "max")?;
        let categories = categories(object)?;
        match kind {
            FeedbackKind::Continuous => {
                if let (Some(min), Some(max)) = (min, max)
                    && min >= max
                {
                    return Err(ValidationError::new("min", "must be less than max"));
                }
                let outside = categories.iter().any(|c| {
                    min.is_some_and(|min| c.value < min) || max.is_some_and(|max| c.value > max)
                });
                if outside {
                    return Err(ValidationError::new(
                        "categories",
                        "values must lie within min and max",
                    ));
                }
            }
            FeedbackKind::Categorical => {
                if min.is_some() || max.is_some() {
                    return Err(ValidationError::new(
                        "min",
                        "categorical configs take no min or max",
                    ));
                }
                if categories.len() < 2 {
                    return Err(ValidationError::new(
                        "categories",
                        "a categorical config needs at least 2 categories",
                    ));
                }
            }
            FeedbackKind::Freeform => {
                if min.is_some() || max.is_some() || !categories.is_empty() {
                    return Err(ValidationError::new(
                        "type",
                        "freeform configs take no min, max or categories",
                    ));
                }
            }
        }
        Ok(Self {
            kind,
            min,
            max,
            categories,
        })
    }

    /// The canonical JSON object: every key present, categories by value.
    pub fn to_json(&self) -> Value {
        let categories: Vec<Value> = self
            .categories
            .iter()
            .map(|c| serde_json::json!({"value": c.value, "label": c.label}))
            .collect();
        serde_json::json!({
            "type": self.kind.as_str(),
            "min": self.min,
            "max": self.max,
            "categories": if self.kind == FeedbackKind::Freeform && categories.is_empty() {
                Value::Null
            } else {
                Value::Array(categories)
            },
        })
    }

    /// Whether `score` (`true` as 1, `false` as 0) is one of the
    /// categories' values.
    fn has_value(&self, score: f64) -> bool {
        let score = score + 0.0;
        self.categories
            .iter()
            .any(|c| c.value.total_cmp(&score).is_eq())
    }

    /// Checks feedback against the config: a continuous score within the
    /// bounds; a categorical score equal to a category's value, and a
    /// categorical value that is a category's label or value. Freeform
    /// feedback, and feedback without score and value, always fits.
    pub fn check(
        &self,
        score: Option<Score>,
        value: Option<&Value>,
    ) -> Result<(), ValidationError> {
        match self.kind {
            FeedbackKind::Freeform => Ok(()),
            FeedbackKind::Continuous => {
                let Some(score) = score.map(Score::as_f64) else {
                    return Ok(());
                };
                let below = self.min.is_some_and(|min| score < min);
                let above = self.max.is_some_and(|max| score > max);
                if below || above {
                    return Err(ValidationError::new(
                        "score",
                        "is outside the min and max of the key's feedback config",
                    ));
                }
                Ok(())
            }
            FeedbackKind::Categorical => {
                if let Some(score) = score
                    && !self.has_value(score.as_f64())
                {
                    return Err(ValidationError::new(
                        "score",
                        "is not a category value of the key's feedback config",
                    ));
                }
                let fits = match value {
                    None | Some(Value::Null) => true,
                    Some(Value::String(label)) => self
                        .categories
                        .iter()
                        .any(|c| c.label.as_deref() == Some(label.as_str())),
                    Some(Value::Number(n)) => n.as_f64().is_some_and(|n| self.has_value(n)),
                    Some(_) => false,
                };
                if !fits {
                    return Err(ValidationError::new(
                        "value",
                        "is not a category label or value of the key's feedback config",
                    ));
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(value: &Value) -> Result<FeedbackConfig, ValidationError> {
        FeedbackConfig::from_json(value)
    }

    #[test]
    fn configs_follow_langsmith_rules() {
        let continuous = parse(&json!({"type": "continuous", "min": 0, "max": 1})).unwrap();
        assert_eq!(continuous.kind, FeedbackKind::Continuous);
        assert_eq!((continuous.min, continuous.max), (Some(0.0), Some(1.0)));
        assert!(parse(&json!({"type": "continuous"})).is_ok());
        assert!(parse(&json!({"type": "freeform", "min": null, "categories": null})).is_ok());
        let scale = json!({"type": "continuous", "min": 1, "max": 5, "categories": [
            {"value": 5, "label": "Excellent"}, {"value": 1, "label": "Poor"}]});
        let scale = parse(&scale).unwrap();
        assert_eq!(scale.categories[0].label.as_deref(), Some("Poor"));

        for (config, field) in [
            (json!([]), ""),
            (json!({"type": "binary"}), "type"),
            (json!({"type": "continuous", "min": 1, "max": 1}), "min"),
            (json!({"type": "continuous", "min": "0"}), "min"),
            (
                json!({"type": "continuous", "max": 1, "categories": [{"value": 2}]}),
                "categories",
            ),
            (
                json!({"type": "categorical", "categories": [{"value": 1, "label": "a"}]}),
                "categories",
            ),
            (
                json!({"type": "categorical", "min": 0, "categories": [{"value": 0}, {"value": 1}]}),
                "min",
            ),
            (
                json!({"type": "categorical", "categories": [{"value": 1, "label": "a"}, {"value": 1, "label": "b"}]}),
                "categories",
            ),
            (
                json!({"type": "categorical", "categories": [{"value": 0, "label": "a"}, {"value": 1, "label": "a"}]}),
                "categories",
            ),
            (
                json!({"type": "categorical", "categories": [{"value": 0, "label": ""}, {"value": 1}]}),
                "categories[0].label",
            ),
            (
                json!({"type": "categorical", "categories": [{"label": "x"}, {"value": 1}]}),
                "categories[0].value",
            ),
            (json!({"type": "freeform", "max": 3}), "type"),
            (
                json!({"type": "continuous", "categories": {}}),
                "categories",
            ),
        ] {
            assert_eq!(parse(&config).unwrap_err().field, field, "{config}");
        }
        let many: Vec<Value> = (0..=MAX_CATEGORIES).map(|v| json!({"value": v})).collect();
        assert!(parse(&json!({"type": "categorical", "categories": many})).is_err());
    }

    #[test]
    fn equal_configs_compare_equal_in_any_order() {
        let a = parse(&json!({"type": "categorical", "categories": [
            {"value": 1, "label": "Pass"}, {"value": 0, "label": "Fail"}]}))
        .unwrap();
        let b = parse(
            &json!({"type": "categorical", "extra": true, "categories": [
            {"value": 0.0, "label": "Fail"}, {"value": 1, "label": "Pass"}]}),
        )
        .unwrap();
        assert_eq!(a, b);
        let c = parse(&json!({"type": "categorical", "categories": [
            {"value": 0, "label": "Fail"}, {"value": 1, "label": "OK"}]}))
        .unwrap();
        assert_ne!(a, c);
        assert_eq!(parse(&a.to_json()).unwrap(), a);
        assert_eq!(
            a.to_json(),
            json!({"type": "categorical", "min": null, "max": null, "categories": [
                {"value": 0.0, "label": "Fail"}, {"value": 1.0, "label": "Pass"}]})
        );
        let freeform = parse(&json!({"type": "freeform"})).unwrap();
        assert_eq!(freeform.to_json()["categories"], Value::Null);
    }

    #[test]
    fn feedback_must_fit_its_config() {
        let continuous = parse(&json!({"type": "continuous", "min": 0, "max": 1})).unwrap();
        assert!(continuous.check(Some(Score::Number(0.5)), None).is_ok());
        assert!(continuous.check(Some(Score::Bool(true)), None).is_ok());
        assert!(continuous.check(None, Some(&json!("anything"))).is_ok());
        assert_eq!(
            continuous
                .check(Some(Score::Number(1.5)), None)
                .unwrap_err()
                .field,
            "score"
        );
        let open = parse(&json!({"type": "continuous", "min": 0})).unwrap();
        assert!(open.check(Some(Score::Number(1e9)), None).is_ok());
        assert!(open.check(Some(Score::Number(-1.0)), None).is_err());

        let categorical = parse(&json!({"type": "categorical", "categories": [
            {"value": 1, "label": "Pass"}, {"value": 0, "label": "Fail"}]}))
        .unwrap();
        assert!(categorical.check(Some(Score::Number(1.0)), None).is_ok());
        assert!(categorical.check(Some(Score::Bool(false)), None).is_ok());
        assert!(
            categorical
                .check(Some(Score::Number(0.0)), Some(&json!("Fail")))
                .is_ok()
        );
        assert!(categorical.check(None, Some(&json!(1))).is_ok());
        assert_eq!(
            categorical
                .check(Some(Score::Number(0.5)), None)
                .unwrap_err()
                .field,
            "score"
        );
        for value in [
            json!("Maybe"),
            json!(2),
            json!({"label": "Pass"}),
            json!(true),
        ] {
            assert_eq!(
                categorical.check(None, Some(&value)).unwrap_err().field,
                "value",
                "{value}"
            );
        }
        let freeform = parse(&json!({"type": "freeform"})).unwrap();
        assert!(
            freeform
                .check(Some(Score::Number(42.0)), Some(&json!({"x": 1})))
                .is_ok()
        );
    }

    #[test]
    fn zero_is_one_category_whatever_its_sign() {
        let negative_stored = parse(&json!({"type": "categorical", "categories": [
            {"value": -0.0, "label": "zero"}, {"value": 1, "label": "one"}]}))
        .unwrap();
        assert!(
            negative_stored
                .check(Some(Score::Number(0.0)), None)
                .is_ok()
        );
        let positive_stored = parse(&json!({"type": "categorical", "categories": [
            {"value": 0, "label": "zero"}, {"value": 1, "label": "one"}]}))
        .unwrap();
        assert!(
            positive_stored
                .check(Some(Score::Number(-0.0)), None)
                .is_ok()
        );
    }

    #[test]
    fn category_counts_and_score_edges_are_exact() {
        let categories: Vec<Value> = (0..MAX_CATEGORIES)
            .map(|i| json!({"value": i, "label": format!("c{i}")}))
            .collect();
        assert!(parse(&json!({"type": "categorical", "categories": categories})).is_ok());
        let continuous = parse(&json!({"type": "continuous", "min": 0, "max": 1})).unwrap();
        assert!(continuous.check(Some(Score::Number(0.0)), None).is_ok());
    }
}
