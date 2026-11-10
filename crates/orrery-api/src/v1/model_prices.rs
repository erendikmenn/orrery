//! Model prices (`api/openapi.yaml`, tag Model prices) that price the
//! caller's workspace: its own rows and the global ones
//! (`docs/contracts/data-model.md` section 9).
//!
//! Rows are only added. A row added here is loaded at once by this
//! process's ingest; ingest processes elsewhere load it within their
//! refresh interval (30 seconds).

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use orrery_core::error::{ErrorCode, ValidationError};
use orrery_core::page::{default_page_size, validate_limit};
use orrery_core::pricing::{
    MAX_DETAIL_NAME_LEN, MAX_DETAIL_PRICES, MAX_PROVIDER_LEN, ModelPrice, PatternError,
    UsdPerMillion, compile_pattern,
};
use orrery_core::time::Timestamp;
use orrery_meta::{MAX_WORKSPACE_PRICES, NewModelPrice, WORKSPACE_PRICE_LIMIT};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::auth::Tenant;
use crate::error::ApiError;
use crate::state::AppState;
use crate::v1::extract::{ApiJson, ApiQuery};

/// The largest priority accepted.
const MAX_PRIORITY: i32 = 1_000_000;

/// A breakdown as a JSON object of numbers.
fn details_json(details: &BTreeMap<String, UsdPerMillion>) -> Value {
    Value::Object(
        details
            .iter()
            .map(|(token_type, price)| (token_type.clone(), Value::from(price.to_f64())))
            .collect::<Map<String, Value>>(),
    )
}

/// The `ModelPrice` schema.
fn price_json(price: &ModelPrice) -> Value {
    json!({
        "id": price.id,
        "workspace_id": price.workspace_id,
        "provider": price.provider,
        "model_pattern": price.model_pattern,
        "input_usd_per_million": price.input.to_f64(),
        "output_usd_per_million": price.output.to_f64(),
        "input_price_details": details_json(&price.input_details),
        "output_price_details": details_json(&price.output_details),
        "valid_from": price.valid_from,
        "priority": price.priority,
        "source": price.source.as_str(),
        "created_at": price.created_at,
    })
}

/// The query of `GET /model-prices`.
#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default = "default_page_size")]
    limit: u32,
}

/// `GET /model-prices`: the workspace's rows and the global ones, newest
/// first.
pub async fn list(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<Response, ApiError> {
    let limit = validate_limit(query.limit)?;
    let page = state
        .meta()
        .model_prices()
        .list(tenant.scope(), limit, query.cursor.as_deref())
        .await?;
    let items: Vec<Value> = page.items.iter().map(price_json).collect();
    Ok(Json(json!({"items": items, "next_cursor": page.next_cursor})).into_response())
}

/// `ModelPriceCreate`.
#[derive(Deserialize)]
pub struct ModelPriceCreate {
    #[serde(default)]
    provider: Option<String>,
    model_pattern: String,
    #[serde(deserialize_with = "orrery_core::json::deserialize_f64")]
    input_usd_per_million: f64,
    #[serde(deserialize_with = "orrery_core::json::deserialize_f64")]
    output_usd_per_million: f64,
    #[serde(default, deserialize_with = "orrery_core::json::deserialize_f64_map")]
    input_price_details: BTreeMap<String, f64>,
    #[serde(default, deserialize_with = "orrery_core::json::deserialize_f64_map")]
    output_price_details: BTreeMap<String, f64>,
    #[serde(default)]
    valid_from: Option<Timestamp>,
    #[serde(default)]
    priority: i32,
}

/// A price of `field`.
fn price(field: &'static str, dollars: f64) -> Result<UsdPerMillion, ValidationError> {
    UsdPerMillion::from_f64(dollars)
        .ok_or_else(|| ValidationError::new(field, "must be a number from 0 to 1000000"))
}

/// A breakdown of `field`.
fn breakdown(
    field: &'static str,
    prices: BTreeMap<String, f64>,
) -> Result<BTreeMap<String, UsdPerMillion>, ValidationError> {
    if prices.len() > MAX_DETAIL_PRICES {
        return Err(ValidationError::new(
            field,
            "may price at most 32 token types",
        ));
    }
    prices
        .into_iter()
        .map(|(token_type, dollars)| {
            if token_type.is_empty()
                || token_type.len() > MAX_DETAIL_NAME_LEN
                || token_type.contains('\0')
            {
                return Err(ValidationError::new(
                    field,
                    "token type names must have 1 to 64 characters",
                ));
            }
            Ok((token_type, price(field, dollars)?))
        })
        .collect()
}

impl ModelPriceCreate {
    /// The row to add, validated.
    fn validate(self) -> Result<NewModelPrice, ValidationError> {
        if let Some(provider) = &self.provider
            && (provider.is_empty() || provider.len() > MAX_PROVIDER_LEN || provider.contains('\0'))
        {
            return Err(ValidationError::new(
                "provider",
                "must have 1 to 128 characters",
            ));
        }
        if self.model_pattern.contains('\0') {
            return Err(ValidationError::new(
                "model_pattern",
                "must not contain NUL",
            ));
        }
        compile_pattern(&self.model_pattern).map_err(|err| {
            ValidationError::new(
                "model_pattern",
                match err {
                    PatternError::Length => "must have 1 to 512 characters",
                    PatternError::Invalid => {
                        "must be a regular expression (Rust regex syntax) of bounded size"
                    }
                },
            )
        })?;
        if !(-MAX_PRIORITY..=MAX_PRIORITY).contains(&self.priority) {
            return Err(ValidationError::new(
                "priority",
                "must be from -1000000 to 1000000",
            ));
        }
        if self.valid_from.is_some_and(|at| !at.is_storable()) {
            return Err(ValidationError::new("valid_from", "is out of range"));
        }
        Ok(NewModelPrice {
            provider: self.provider,
            model_pattern: self.model_pattern,
            input: price("input_usd_per_million", self.input_usd_per_million)?,
            output: price("output_usd_per_million", self.output_usd_per_million)?,
            input_details: breakdown("input_price_details", self.input_price_details)?,
            output_details: breakdown("output_price_details", self.output_price_details)?,
            valid_from: self.valid_from,
            priority: self.priority,
        })
    }
}

/// `POST /model-prices`: adds a row of the workspace, loaded by this
/// process's ingest before the answer.
pub async fn create(
    State(state): State<AppState>,
    tenant: Tenant,
    ApiJson(body): ApiJson<ModelPriceCreate>,
) -> Result<Response, ApiError> {
    let new = body.validate().map_err(|err| ApiError::invalid(&err))?;
    let created = match state
        .meta()
        .model_prices()
        .create(tenant.scope(), &new)
        .await
    {
        Err(err) if err.violates(WORKSPACE_PRICE_LIMIT) => {
            return Err(ApiError::new(
                ErrorCode::Conflict,
                format!("a workspace may add at most {MAX_WORKSPACE_PRICES} model prices"),
            ));
        }
        created => created?,
    };
    if let Some(ingest) = state.ingest() {
        // A failure is logged; the refresh loop loads the row later.
        let _ = ingest.reload_prices().await;
    }
    tracing::info!(price = %created.id, "model price added");
    Ok((StatusCode::CREATED, Json(price_json(&created))).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(value: &Value) -> ModelPriceCreate {
        serde_json::from_value(value.clone()).unwrap()
    }

    /// Prices go through the token helpers. This build has `float_roundtrip`,
    /// so their rounding is pinned in orrery-core; the refusal names them.
    #[test]
    fn prices_are_read_from_their_tokens() {
        for field in [
            r#"{"input_usd_per_million":1e400}"#,
            r#"{"output_usd_per_million":1e400}"#,
            r#"{"input_price_details":{"a":1e400}}"#,
            r#"{"output_price_details":{"a":1e400}}"#,
        ] {
            let Err(err) = crate::v1::extract::decode_json::<ModelPriceCreate>(field.as_bytes())
            else {
                panic!("{field} was read");
            };
            let said = format!("{} {:?}", err.message, err.details);
            assert!(said.contains("number must be finite"), "{field}: {said}");
        }
    }

    #[test]
    fn submissions_are_validated_by_field() {
        let valid = json!({
            "model_pattern": "^m$", "input_usd_per_million": 0.15,
            "output_usd_per_million": 0.6,
            "input_price_details": {"cache_read": 0.075},
        });
        let new = body(&valid).validate().unwrap();
        assert_eq!(new.input.as_nanos(), 150_000_000);
        assert_eq!(new.input_details["cache_read"].as_nanos(), 75_000_000);
        assert_eq!(new.priority, 0);
        for (change, field) in [
            (json!({"model_pattern": "("}), "model_pattern"),
            (json!({"model_pattern": ""}), "model_pattern"),
            (json!({"provider": ""}), "provider"),
            (
                json!({"input_usd_per_million": -1.0}),
                "input_usd_per_million",
            ),
            (
                json!({"output_usd_per_million": 2e6}),
                "output_usd_per_million",
            ),
            (json!({"priority": 2_000_000}), "priority"),
            (
                json!({"input_price_details": {"": 1.0}}),
                "input_price_details",
            ),
            (
                json!({"output_price_details": {"reasoning": -1.0}}),
                "output_price_details",
            ),
        ] {
            let mut submitted = valid.clone();
            for (key, value) in change.as_object().unwrap() {
                submitted[key] = value.clone();
            }
            let err = body(&submitted).validate().unwrap_err();
            assert_eq!(err.field, field, "{change}");
        }
    }
}
