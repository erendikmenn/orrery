//! F-17: judge output schemas against ADR 0016.

use orrery_core::evaluator::schema::{
    MAX_ENUM_VALUE_LEN, MAX_ENUM_VALUES, MAX_PROPERTIES, OutputSchema, PropertyType,
    is_property_name,
};

fn check(schema: &OutputSchema) {
    if schema.validate().is_err() {
        return;
    }
    assert!((1..=MAX_PROPERTIES).contains(&schema.properties.len()));
    for (i, (name, property)) in schema.properties.iter().enumerate() {
        assert!(is_property_name(name), "{name:?}");
        assert!(schema.properties[..i].iter().all(|(other, _)| other != name));
        assert_eq!(schema.property(name), Some(property));
        if let Some(values) = &property.values {
            assert_eq!(property.kind, PropertyType::String);
            assert!((1..=MAX_ENUM_VALUES).contains(&values.len()));
            assert!(values.iter().all(|v| {
                !v.is_empty() && v.len() <= MAX_ENUM_VALUE_LEN && !v.contains('\0')
            }));
        }
        let bounded = property.minimum.is_some() || property.maximum.is_some();
        if bounded {
            assert!(matches!(property.kind, PropertyType::Number | PropertyType::Integer));
        }
        if let (Some(min), Some(max)) = (property.minimum, property.maximum) {
            assert!(min <= max);
        }
        assert!(property.minimum.is_none_or(f64::is_finite));
        assert!(property.maximum.is_none_or(f64::is_finite));
    }
    // What is stored reads back as the same schema, property order kept.
    let text = serde_json::to_string(schema).unwrap();
    let again: OutputSchema = serde_json::from_str(&text).unwrap();
    assert_eq!(&again, schema, "{text}");
    assert!(again.validate().is_ok());
    let names: Vec<&str> = again.names().collect();
    assert_eq!(names.len(), schema.properties.len());
}

pub fn run(data: &[u8]) {
    let text = orrery_ingest::json::repair(data);
    if let Ok(schema) = serde_json::from_str::<OutputSchema>(&text) {
        check(&schema);
    }
}
