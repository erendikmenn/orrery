//! `orrery admin sync-prices`: global model prices from OpenRouter's public
//! models API (`docs/contracts/data-model.md` section 9).
//!
//! The API lists every model OpenRouter serves with the vendor's price per
//! token. Each model becomes one row: `provider` NULL, a pattern matching
//! exactly its OpenRouter id and its dated canonical name, `prompt` and
//! `completion` as the input and output prices, and, when above zero,
//! `input_cache_read` / `input_cache_write` as the `cache_read` /
//! `cache_creation` prices and `internal_reasoning` as the `reasoning`
//! price. Models without a fixed price (negative figures, as for routers)
//! are skipped; price tiers (`overrides`) are not modeled.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context as _, bail};
use bytes::Bytes;
use http_body_util::{BodyExt as _, Empty, Limited};
use orrery_core::pricing::{MAX_PATTERN_LEN, UsdPerMillion, exact_pattern};
use orrery_meta::NewModelPrice;
use serde::Deserialize;
use url::Url;

/// OpenRouter's public models API.
pub const MODELS_URL: &str = "https://openrouter.ai/api/v1/models";
/// The largest response read.
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
/// How long the whole download may take.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
struct Models {
    data: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
    #[serde(default)]
    canonical_slug: Option<String>,
    #[serde(default)]
    pricing: Option<Pricing>,
}

#[derive(Deserialize)]
struct Pricing {
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    completion: Option<String>,
    #[serde(default)]
    input_cache_read: Option<String>,
    #[serde(default)]
    input_cache_write: Option<String>,
    #[serde(default)]
    internal_reasoning: Option<String>,
}

/// The rows of a models API response, and how many models were skipped.
#[derive(Debug)]
pub struct Imported {
    /// One row per model with fixed prices.
    pub prices: Vec<NewModelPrice>,
    /// Models without a usable price.
    pub skipped: usize,
}

/// A breakdown entry when its price is above zero.
fn detail(details: &mut BTreeMap<String, UsdPerMillion>, token_type: &str, price: Option<&str>) {
    if let Some(price) = price
        .and_then(UsdPerMillion::parse_per_token)
        .filter(|price| *price > UsdPerMillion::ZERO)
    {
        details.insert(token_type.to_owned(), price);
    }
}

/// Parses a models API response into price rows.
pub fn prices_from_models(body: &[u8]) -> anyhow::Result<Imported> {
    let models: Models =
        serde_json::from_slice(body).context("the response is not a models list")?;
    let mut prices = Vec::with_capacity(models.data.len());
    let mut skipped = 0;
    for model in models.data {
        let pricing = model.pricing.as_ref();
        let input = pricing
            .and_then(|p| p.prompt.as_deref())
            .and_then(UsdPerMillion::parse_per_token);
        let output = pricing
            .and_then(|p| p.completion.as_deref())
            .and_then(UsdPerMillion::parse_per_token);
        let mut names = vec![model.id.as_str()];
        if let Some(slug) = model.canonical_slug.as_deref()
            && slug != model.id
            && !slug.is_empty()
        {
            names.push(slug);
        }
        let pattern = exact_pattern(&names);
        let (Some(input), Some(output), Some(pricing)) = (input, output, pricing) else {
            skipped += 1;
            continue;
        };
        if model.id.is_empty() || pattern.len() > MAX_PATTERN_LEN {
            skipped += 1;
            continue;
        }
        let mut input_details = BTreeMap::new();
        detail(
            &mut input_details,
            "cache_read",
            pricing.input_cache_read.as_deref(),
        );
        detail(
            &mut input_details,
            "cache_creation",
            pricing.input_cache_write.as_deref(),
        );
        let mut output_details = BTreeMap::new();
        detail(
            &mut output_details,
            "reasoning",
            pricing.internal_reasoning.as_deref(),
        );
        prices.push(NewModelPrice {
            provider: None,
            model_pattern: pattern,
            input,
            output,
            input_details,
            output_details,
            valid_from: None,
            priority: 0,
        });
    }
    Ok(Imported { prices, skipped })
}

/// Downloads `url` (HTTPS, or HTTP on a loopback host) within the size
/// and time limits.
pub async fn download(url: &Url) -> anyhow::Result<Bytes> {
    let loopback = url.host().is_some_and(|host| match host {
        url::Host::Domain(name) => name == "localhost",
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    });
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        bail!("the prices URL must be https:// (or http:// on a loopback host)");
    }
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let https = hyper_rustls::HttpsConnectorBuilder::new()
        .with_provider_and_native_roots(provider)
        .context("no TLS root certificates")?
        .https_or_http()
        .enable_http1()
        .build();
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build::<_, Empty<Bytes>>(https);
    let request = hyper::Request::get(url.as_str())
        .header(hyper::header::ACCEPT, "application/json")
        .header(
            hyper::header::USER_AGENT,
            concat!("orrery/", env!("CARGO_PKG_VERSION")),
        )
        .body(Empty::new())
        .context("invalid prices URL")?;
    let fetch = async {
        let response = client
            .request(request)
            .await
            .context("the prices request failed")?;
        let status = response.status();
        if !status.is_success() {
            bail!("the prices request was answered {status}");
        }
        let body = Limited::new(response.into_body(), MAX_RESPONSE_BYTES)
            .collect()
            .await
            .map_err(|err| anyhow::anyhow!("reading the prices failed: {err}"))?;
        Ok(body.to_bytes())
    };
    tokio::time::timeout(DOWNLOAD_TIMEOUT, fetch)
        .await
        .context("the prices download timed out")?
}

#[cfg(test)]
mod tests {
    use orrery_core::pricing::compile_pattern;

    use super::*;

    /// A trimmed response of the models API (2026-10-28).
    const SAMPLE: &str = r#"{"data": [
        {"id": "anthropic/claude-haiku-5.5",
         "canonical_slug": "anthropic/claude-haiku-5.5-20261007",
         "name": "Anthropic: Claude Haiku 5.5",
         "pricing": {"prompt": "0.0000001", "completion": "0.0000005",
                     "input_cache_read": "0.00000001", "input_cache_write": "0.000000125",
                     "internal_reasoning": "0",
                     "overrides": [{"min_prompt_tokens": 200000, "prompt": "0.0000002"}]}},
        {"id": "google/gemma-4-31b-it:free", "canonical_slug": "google/gemma-4-31b-it-20260402",
         "pricing": {"prompt": "0", "completion": "0"}},
        {"id": "openrouter/auto", "pricing": {"prompt": "-1", "completion": "-1"}},
        {"id": "no/pricing"},
        {"id": "x/reasoner", "pricing": {"prompt": "0.000001", "completion": "0.000002",
                                         "internal_reasoning": "0.000003"}}
    ]}"#;

    #[test]
    fn models_become_rows_with_exact_patterns() {
        let imported = prices_from_models(SAMPLE.as_bytes()).unwrap();
        assert_eq!(imported.skipped, 2);
        assert_eq!(imported.prices.len(), 3);
        let haiku = &imported.prices[0];
        assert_eq!(haiku.provider, None);
        assert_eq!(haiku.input, UsdPerMillion::parse("0.1").unwrap());
        assert_eq!(haiku.output, UsdPerMillion::parse("0.5").unwrap());
        assert_eq!(
            haiku.input_details["cache_read"],
            UsdPerMillion::parse("0.01").unwrap()
        );
        assert_eq!(
            haiku.input_details["cache_creation"],
            UsdPerMillion::parse("0.125").unwrap()
        );
        assert!(haiku.output_details.is_empty());
        let regex = compile_pattern(&haiku.model_pattern).unwrap();
        assert!(regex.is_match("anthropic/claude-haiku-5.5"));
        assert!(regex.is_match("anthropic/claude-haiku-5.5-20261007"));
        assert!(!regex.is_match("anthropic/claude-haiku-5.5x"));
        // Free models cost zero; a reasoning price above zero is kept.
        assert_eq!(imported.prices[1].input, UsdPerMillion::ZERO);
        assert_eq!(
            imported.prices[2].output_details["reasoning"],
            UsdPerMillion::parse("3").unwrap()
        );
        assert!(prices_from_models(b"[]").is_err());
    }

    #[tokio::test]
    async fn only_https_or_loopback_http_is_downloaded() {
        let err = download(&Url::parse("http://example.com/models").unwrap())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("https"), "{err}");
    }
}
