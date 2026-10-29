//! LIM-042: independently specified boundaries of evaluator definitions.
#![allow(clippy::unwrap_used, clippy::panic)]

use orrery_core::evaluator::{EvaluatorConfig, validate_name};
use serde_json::{Value, json};

fn code() -> Value {
    json!({"kind":"code", "config":{"source":"def evaluate(run, example):\n return {}\n"}})
}

fn judge() -> Value {
    json!({"kind":"llm_judge", "config":{
        "model":"m", "messages":[{"role":"user","content":"OK"}],
        "output_schema":{"type":"object", "properties":{"score":{"type":"string"}},
            "required":["score"], "additionalProperties":false}
    }})
}

fn validate(body: &Value) -> Result<(), String> {
    let config: EvaluatorConfig =
        serde_json::from_value(body.clone()).map_err(|e| e.to_string())?;
    config.validate().map_err(|e| e.to_string())?;
    let roundtrip =
        EvaluatorConfig::from_stored(config.kind(), &config.config_json().unwrap()).unwrap();
    assert_eq!(config, roundtrip);
    Ok(())
}

#[test]
fn acceptance_evaluator_name_and_description_boundaries() {
    for name_len in [1, 256] {
        assert!(validate_name(&"n".repeat(name_len), Some(&"d".repeat(4096))).is_ok());
    }
    for (name, description) in [
        (String::new(), String::new()),
        ("n".repeat(257), String::new()),
        ("n".to_owned(), "d".repeat(4097)),
    ] {
        let error = validate_name(&name, Some(&description)).unwrap_err();
        assert!(!error.to_string().is_empty());
    }
}

#[test]
fn acceptance_code_definition_and_key_boundaries() {
    let source = "def evaluate(run, example):\n return {}\n";
    for (field, valid, invalid) in [
        ("timeout_seconds", json!(1), json!(0)),
        ("timeout_seconds", json!(300), json!(301)),
        ("memory_mb", json!(64), json!(63)),
        ("memory_mb", json!(4096), json!(4097)),
        ("source", json!(source), json!("")),
        (
            "source",
            json!(format!("{source}{}", "#".repeat(65536 - source.len()))),
            json!(format!("{source}{}", "#".repeat(65537 - source.len()))),
        ),
    ] {
        let mut body = code();
        body["config"][field] = valid;
        assert!(validate(&body).is_ok(), "{field}");
        body["config"][field] = invalid;
        assert!(validate(&body).unwrap_err().contains(field));
    }
    let config: EvaluatorConfig = serde_json::from_value(code()).unwrap();
    for count in [1, 20] {
        let keys: Vec<String> = (0..count).map(|i| format!("key{i}")).collect();
        assert_eq!(config.feedback_keys(&keys).unwrap(), keys);
    }
    for count in [0, 21] {
        let keys: Vec<String> = (0..count).map(|i| format!("key{i}")).collect();
        assert!(
            config
                .feedback_keys(&keys)
                .unwrap_err()
                .to_string()
                .contains("feedback_keys")
        );
    }
}

#[test]
fn acceptance_judge_prompt_and_generation_boundaries() {
    for (field, valid, invalid) in [
        ("model", json!("x"), json!("")),
        ("model", json!("x".repeat(256)), json!("x".repeat(257))),
        ("temperature", json!(0), json!(-0.000_000_1)),
        ("temperature", json!(2), json!(2.000_000_1)),
        ("max_tokens", json!(1), json!(0)),
        ("max_tokens", json!(16384), json!(16385)),
        (
            "messages",
            json!([{"role":"user","content":"x"}]),
            json!([]),
        ),
        (
            "messages",
            json!(vec![json!({"role":"user","content":"x"}); 50]),
            json!(vec![json!({"role":"user","content":"x"}); 51]),
        ),
        (
            "messages",
            json!([{"role":"user","content":"x".repeat(65536)}]),
            json!([{"role":"user","content":"x".repeat(65537)}]),
        ),
    ] {
        let mut body = judge();
        body["config"][field] = valid;
        assert!(validate(&body).is_ok(), "{field}");
        body["config"][field] = invalid;
        assert!(validate(&body).unwrap_err().contains(field));
    }
}

#[test]
fn acceptance_judge_output_schema_boundaries() {
    for (dimension, good, bad) in [
        ("properties", 1, 0),
        ("properties", 20, 21),
        ("name", 1, 0),
        ("name", 64, 65),
        ("enum", 1, 0),
        ("enum", 50, 51),
    ] {
        for (size, accepted) in [(good, true), (bad, false)] {
            let mut body = judge();
            let mut names: Vec<String> = match dimension {
                "properties" => (0..size).map(|i| format!("key{i}")).collect(),
                "name" => vec!["x".repeat(size)],
                _ => vec!["score".to_owned()],
            };
            // serde_json::Value maps serialize lexically in this crate.
            names.sort();
            let mut properties = serde_json::Map::new();
            for name in &names {
                let mut property = json!({"type":"string"});
                if dimension == "enum" {
                    property["enum"] =
                        json!((0..size).map(|i| format!("v{i}")).collect::<Vec<_>>());
                }
                properties.insert(name.clone(), property);
            }
            body["config"]["output_schema"]["properties"] = json!(properties);
            body["config"]["output_schema"]["required"] = json!(names);
            if accepted {
                validate(&body).unwrap();
                let config: EvaluatorConfig = serde_json::from_value(body).unwrap();
                assert_eq!(config.feedback_keys(&[]).unwrap(), names);
            } else {
                let error = validate(&body).unwrap_err();
                assert!(
                    error.contains("propert") || error.contains("enum"),
                    "{dimension} {size}: {error}"
                );
            }
        }
    }
}
