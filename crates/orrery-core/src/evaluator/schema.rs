//! The output schema of LLM-as-judge evaluators
//! (`docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md`).
//!
//! A JSON Schema object whose properties are the judge's answer: each a
//! `boolean`, `number` or `integer` (a feedback score) or a `string` (a
//! feedback value, optionally from an `enum`), every one required. The
//! properties keep the order they were written in, since a model answers
//! them in that order: [`OutputSchema`] (de)serializes them as an ordered
//! list, and the stores keep its JSON text, not `jsonb`.

use std::fmt;

use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::ValidationError;

/// The most properties of an output schema.
pub const MAX_PROPERTIES: usize = 20;
/// The longest property name.
pub const MAX_PROPERTY_NAME_LEN: usize = 64;
/// The longest description of a schema or a property.
pub const MAX_DESCRIPTION_LEN: usize = 4_096;
/// The most values of a string property's `enum`.
pub const MAX_ENUM_VALUES: usize = 50;
/// The longest value of an `enum`.
pub const MAX_ENUM_VALUE_LEN: usize = 256;

/// The JSON type of a property.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PropertyType {
    /// A boolean score (stored as 1 or 0, read back as a boolean).
    Boolean,
    /// A numeric score.
    Number,
    /// A whole-number score.
    Integer,
    /// A string value.
    String,
}

impl PropertyType {
    /// The JSON Schema name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Boolean => "boolean",
            Self::Number => "number",
            Self::Integer => "integer",
            Self::String => "string",
        }
    }

    /// Whether the property becomes a feedback score (else a value).
    pub const fn is_score(self) -> bool {
        !matches!(self, Self::String)
    }
}

/// One property of the answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PropertySchema {
    /// Its type.
    #[serde(rename = "type")]
    pub kind: PropertyType,
    /// What it means, for the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The values a string may take.
    #[serde(default, rename = "enum", skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<String>>,
    /// The smallest number allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::json::deserialize_optional_f64")]
    pub minimum: Option<f64>,
    /// The largest number allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "crate::json::deserialize_optional_f64")]
    pub maximum: Option<f64>,
}

impl PropertySchema {
    fn validate(&self) -> Result<(), ValidationError> {
        if let Some(description) = &self.description {
            check_description("description", description)?;
        }
        if let Some(values) = &self.values {
            if self.kind != PropertyType::String {
                return Err(ValidationError::new("enum", "is allowed for strings only"));
            }
            if values.is_empty() || values.len() > MAX_ENUM_VALUES {
                return Err(ValidationError::new(
                    "enum",
                    format!("must have 1 to {MAX_ENUM_VALUES} values"),
                ));
            }
            for (i, value) in values.iter().enumerate() {
                if value.is_empty() || value.len() > MAX_ENUM_VALUE_LEN || value.contains('\0') {
                    return Err(ValidationError::new(
                        format!("enum[{i}]"),
                        format!("must be 1 to {MAX_ENUM_VALUE_LEN} bytes without NUL"),
                    ));
                }
                if values.iter().take(i).any(|earlier| earlier == value) {
                    return Err(ValidationError::new(format!("enum[{i}]"), "is repeated"));
                }
            }
        }
        for (field, bound) in [("minimum", self.minimum), ("maximum", self.maximum)] {
            if let Some(bound) = bound {
                if !self.kind.is_score() || self.kind == PropertyType::Boolean {
                    return Err(ValidationError::new(field, "is allowed for numbers only"));
                }
                if !bound.is_finite() {
                    return Err(ValidationError::new(field, "must be a finite number"));
                }
            }
        }
        if let (Some(min), Some(max)) = (self.minimum, self.maximum)
            && min > max
        {
            return Err(ValidationError::new(
                "maximum",
                "must not be below the minimum",
            ));
        }
        Ok(())
    }
}

fn check_description(field: &str, text: &str) -> Result<(), ValidationError> {
    if text.len() > MAX_DESCRIPTION_LEN || text.contains('\0') {
        return Err(ValidationError::new(
            field,
            format!("must be at most {MAX_DESCRIPTION_LEN} bytes without NUL"),
        ));
    }
    Ok(())
}

/// Whether `name` may name a property: 1 to 64 ASCII letters, digits,
/// `_` and `-` (it is a feedback key, and every provider accepts these).
pub fn is_property_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_PROPERTY_NAME_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A judge's output schema, its properties in order.
#[derive(Clone, Debug, PartialEq)]
pub struct OutputSchema {
    /// A title, for the model.
    pub title: Option<String>,
    /// A description, for the model.
    pub description: Option<String>,
    /// The properties, in order.
    pub properties: Vec<(String, PropertySchema)>,
}

impl OutputSchema {
    /// Checks the schema: 1 to [`MAX_PROPERTIES`] valid, distinct
    /// properties.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if let Some(title) = &self.title {
            check_description("title", title)?;
        }
        if let Some(description) = &self.description {
            check_description("description", description)?;
        }
        if self.properties.is_empty() || self.properties.len() > MAX_PROPERTIES {
            return Err(ValidationError::new(
                "properties",
                format!("must have 1 to {MAX_PROPERTIES} properties"),
            ));
        }
        for (i, (name, property)) in self.properties.iter().enumerate() {
            if !is_property_name(name) {
                return Err(ValidationError::new(
                    "properties",
                    format!(
                        "property names must be 1 to {MAX_PROPERTY_NAME_LEN} ASCII letters, digits, _ and -"
                    ),
                ));
            }
            if self
                .properties
                .iter()
                .take(i)
                .any(|(other, _)| other == name)
            {
                return Err(ValidationError::new("properties", "repeat a property name"));
            }
            property
                .validate()
                .map_err(|e| e.within(&format!("properties.{name}")))?;
        }
        Ok(())
    }

    /// The property named `name`.
    pub fn property(&self, name: &str) -> Option<&PropertySchema> {
        self.properties
            .iter()
            .find(|(other, _)| other == name)
            .map(|(_, property)| property)
    }

    /// The property names, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.properties.iter().map(|(name, _)| name.as_str())
    }
}

/// The properties as an ordered JSON object.
struct OrderedProperties<'a>(&'a [(String, PropertySchema)]);

impl Serialize for OrderedProperties<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (name, property) in self.0 {
            map.serialize_entry(name, property)?;
        }
        map.end()
    }
}

/// The required list: every property, in order.
struct Required<'a>(&'a [(String, PropertySchema)]);

impl Serialize for Required<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(|(name, _)| name))
    }
}

impl Serialize for OutputSchema {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", "object")?;
        if let Some(title) = &self.title {
            map.serialize_entry("title", title)?;
        }
        if let Some(description) = &self.description {
            map.serialize_entry("description", description)?;
        }
        map.serialize_entry("properties", &OrderedProperties(&self.properties))?;
        map.serialize_entry("required", &Required(&self.properties))?;
        map.serialize_entry("additionalProperties", &false)?;
        map.end()
    }
}

/// Reads a JSON object's entries in document order.
struct PropertiesVisitor;

impl<'de> Visitor<'de> for PropertiesVisitor {
    type Value = Vec<(String, PropertySchema)>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object of property schemas")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut properties = Vec::new();
        while let Some((name, property)) = map.next_entry::<String, PropertySchema>()? {
            if properties.len() >= MAX_PROPERTIES {
                return Err(de::Error::custom(format!(
                    "at most {MAX_PROPERTIES} properties"
                )));
            }
            properties.push((name, property));
        }
        Ok(properties)
    }
}

struct Properties(Vec<(String, PropertySchema)>);

impl<'de> Deserialize<'de> for Properties {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(PropertiesVisitor).map(Self)
    }
}

/// The keys an output schema may have.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSchema {
    #[serde(rename = "$schema", default)]
    _schema: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    properties: Properties,
    #[serde(default)]
    required: Option<Vec<String>>,
    #[serde(rename = "additionalProperties", default)]
    additional_properties: Option<bool>,
}

impl<'de> Deserialize<'de> for OutputSchema {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawSchema::deserialize(deserializer)?;
        if raw.kind != "object" {
            return Err(de::Error::custom("an output schema's type must be object"));
        }
        if raw.additional_properties == Some(true) {
            return Err(de::Error::custom(
                "an output schema's additionalProperties must be false",
            ));
        }
        let properties = raw.properties.0;
        if let Some(required) = &raw.required {
            let every = required.len() == properties.len()
                && properties.iter().all(|(name, _)| required.contains(name));
            if !every {
                return Err(de::Error::custom(
                    "an output schema requires every property (required lists them all, or is left out)",
                ));
            }
        }
        Ok(Self {
            title: raw.title,
            description: raw.description,
            properties,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn properties_keep_their_order_both_ways() {
        let text = r#"{"type": "object", "properties": {
            "reasoning": {"type": "string", "description": "Think first."},
            "correct": {"type": "boolean"},
            "score": {"type": "number", "minimum": 0, "maximum": 1},
            "grade": {"type": "string", "enum": ["good", "bad"]}}}"#;
        let schema: OutputSchema = serde_json::from_str(text).unwrap();
        schema.validate().unwrap();
        let names: Vec<&str> = schema.names().collect();
        assert_eq!(names, ["reasoning", "correct", "score", "grade"]);
        let written = serde_json::to_string(&schema).unwrap();
        let reasoning = written.find("\"reasoning\"").unwrap();
        let grade = written.find("\"grade\"").unwrap();
        assert!(reasoning < grade, "{written}");
        assert!(written.contains(r#""required":["reasoning","correct","score","grade"]"#));
        assert!(written.contains(r#""additionalProperties":false"#));
        let back: OutputSchema = serde_json::from_str(&written).unwrap();
        assert_eq!(back, schema);
        assert!(PropertyType::Boolean.is_score());
        assert!(!PropertyType::String.is_score());
    }

    #[test]
    fn unsupported_schemas_are_refused() {
        for bad in [
            json!({"type": "array", "properties": {"a": {"type": "boolean"}}}),
            json!({"type": "object"}),
            json!({"type": "object", "properties": {"a": {"type": "object"}}}),
            json!({"type": "object", "properties": {"a": {"type": "boolean", "format": "x"}}}),
            json!({"type": "object", "properties": {"a": {"type": "boolean"}}, "oneOf": []}),
            json!({"type": "object", "properties": {"a": {"type": "boolean"}},
                   "additionalProperties": true}),
            json!({"type": "object", "properties": {"a": {"type": "boolean"},
                   "b": {"type": "number"}}, "required": ["a"]}),
        ] {
            assert!(
                serde_json::from_value::<OutputSchema>(bad.clone()).is_err(),
                "{bad}"
            );
        }
        for invalid in [
            json!({"type": "object", "properties": {}}),
            json!({"type": "object", "properties": {"a b": {"type": "boolean"}}}),
            json!({"type": "object", "properties": {"a": {"type": "boolean", "enum": ["x"]}}}),
            json!({"type": "object", "properties": {"a": {"type": "string", "enum": []}}}),
            json!({"type": "object", "properties": {"a": {"type": "string", "enum": ["x", "x"]}}}),
            json!({"type": "object", "properties": {"a": {"type": "string", "minimum": 1}}}),
            json!({"type": "object", "properties": {"a": {"type": "number",
                   "minimum": 2, "maximum": 1}}}),
        ] {
            let schema: OutputSchema = serde_json::from_value(invalid.clone()).unwrap();
            assert!(schema.validate().is_err(), "{invalid}");
        }
        let many: serde_json::Map<String, serde_json::Value> = (0..=MAX_PROPERTIES)
            .map(|i| (format!("p{i}"), json!({"type": "boolean"})))
            .collect();
        assert!(
            serde_json::from_value::<OutputSchema>(json!({"type": "object", "properties": many}))
                .is_err()
        );
        let ok = json!({"$schema": "https://json-schema.org/draft/2020-12/schema",
                        "type": "object", "title": "Verdict",
                        "properties": {"a": {"type": "integer"}}, "required": ["a"],
                        "additionalProperties": false});
        let schema: OutputSchema = serde_json::from_value(ok).unwrap();
        schema.validate().unwrap();
        assert_eq!(schema.title.as_deref(), Some("Verdict"));
        assert!(schema.property("a").is_some());
    }

    fn with_property(property: &serde_json::Value) -> OutputSchema {
        serde_json::from_value(json!({"type": "object", "properties": {"a": property}})).unwrap()
    }

    #[test]
    fn property_types_have_their_json_schema_names() {
        for (kind, name) in [
            (PropertyType::Boolean, "boolean"),
            (PropertyType::Number, "number"),
            (PropertyType::Integer, "integer"),
            (PropertyType::String, "string"),
        ] {
            assert_eq!(kind.as_str(), name);
            assert_eq!(serde_json::to_value(kind).unwrap(), json!(name));
        }
    }

    #[test]
    fn enum_values_end_at_their_limit_and_at_nul() {
        let longest = "v".repeat(MAX_ENUM_VALUE_LEN);
        with_property(&json!({"type": "string", "enum": [longest]}))
            .validate()
            .unwrap();
        let too_long = "v".repeat(MAX_ENUM_VALUE_LEN + 1);
        for bad in ["", "v\0", too_long.as_str()] {
            let error = with_property(&json!({"type": "string", "enum": [bad]}))
                .validate()
                .unwrap_err();
            assert_eq!(error.field, "properties.a.enum[0]", "{bad:?}");
        }
    }

    #[test]
    fn a_minimum_may_equal_its_maximum() {
        with_property(&json!({"type": "number", "minimum": 1, "maximum": 1}))
            .validate()
            .unwrap();
    }

    #[test]
    fn descriptions_and_titles_end_at_their_limit_and_at_nul() {
        let longest = "d".repeat(MAX_DESCRIPTION_LEN);
        let too_long = "d".repeat(MAX_DESCRIPTION_LEN + 1);
        let mut schema = with_property(&json!({"type": "boolean"}));
        schema.title = Some(longest.clone());
        schema.validate().unwrap();
        for bad in ["d\0", too_long.as_str()] {
            schema.title = Some(bad.to_owned());
            assert_eq!(schema.validate().unwrap_err().field, "title", "{bad:?}");
        }
        schema.title = None;
        schema.description = Some(longest.clone());
        schema.validate().unwrap();
        for bad in ["d\0", too_long.as_str()] {
            schema.description = Some(bad.to_owned());
            assert_eq!(
                schema.validate().unwrap_err().field,
                "description",
                "{bad:?}"
            );
        }
        with_property(&json!({"type": "boolean", "description": longest}))
            .validate()
            .unwrap();
        for bad in ["d\0", too_long.as_str()] {
            let error = with_property(&json!({"type": "boolean", "description": bad}))
                .validate()
                .unwrap_err();
            assert_eq!(error.field, "properties.a.description", "{bad:?}");
        }
    }

    #[test]
    fn property_names_allow_letters_digits_underscore_and_hyphen() {
        for good in ["a_b", "a-b", "A9", "-", "_"] {
            assert!(is_property_name(good), "{good}");
        }
        assert!(is_property_name(&"p".repeat(MAX_PROPERTY_NAME_LEN)));
        assert!(!is_property_name(&"p".repeat(MAX_PROPERTY_NAME_LEN + 1)));
        for bad in ["", "a b", "a.b", "é"] {
            assert!(!is_property_name(bad), "{bad}");
        }
    }

    #[test]
    fn properties_that_are_not_an_object_say_what_was_expected() {
        let error =
            serde_json::from_value::<OutputSchema>(json!({"type": "object", "properties": ["a"]}))
                .unwrap_err()
                .to_string();
        assert!(error.contains("an object of property schemas"), "{error}");
    }

    #[test]
    fn required_must_name_exactly_the_properties() {
        let schema = |required: serde_json::Value| {
            serde_json::from_value::<OutputSchema>(json!({"type": "object",
                "properties": {"a": {"type": "boolean"}, "b": {"type": "number"}},
                "required": required}))
        };
        assert!(schema(json!(["b", "a"])).is_ok());
        // As many names as properties, one of them unknown.
        assert!(schema(json!(["a", "c"])).is_err());
        // Every property named, plus one that is not a property.
        assert!(schema(json!(["a", "b", "c"])).is_err());
    }
}
