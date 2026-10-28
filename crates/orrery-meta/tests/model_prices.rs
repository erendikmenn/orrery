//! Model prices against a real Postgres (`docs/contracts/data-model.md`
//! sections 9 and 12).

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod common;

use std::collections::BTreeMap;

use common::TestDb;
use orrery_core::pricing::{PriceBook, PriceQuery, PriceSource, UsdPerMillion, compile_pattern};
use orrery_core::time::Timestamp;
use orrery_meta::{MetaError, NewModelPrice};

fn usd(text: &str) -> UsdPerMillion {
    UsdPerMillion::parse(text).unwrap()
}

fn new_price(pattern: &str) -> NewModelPrice {
    NewModelPrice {
        provider: None,
        model_pattern: pattern.to_owned(),
        input: usd("0.15"),
        output: usd("0.6"),
        input_details: BTreeMap::new(),
        output_details: BTreeMap::new(),
        valid_from: None,
        priority: 0,
    }
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_seed_prices_common_models_out_of_the_box() {
    let db = TestDb::new().await;
    let prices = db.meta.model_prices().all().await.unwrap();
    assert!(prices.len() >= 15, "{}", prices.len());
    for price in &prices {
        assert_eq!(price.source, PriceSource::Seed);
        assert_eq!(price.workspace_id, None);
        assert_eq!(price.provider, None);
        assert_eq!(price.valid_from, None);
        compile_pattern(&price.model_pattern).unwrap();
    }
    let book = PriceBook::new(prices);
    let scope = db.scope().await;
    let now = Timestamp::now();
    let find = |model: &'static str, provider: Option<&'static str>| {
        book.find(&PriceQuery {
            workspace_id: scope.workspace_id(),
            model,
            provider,
            start_time: now,
            received_at: now,
        })
        .cloned()
    };
    // OpenRouter's name through the OpenAI client, the vendor's own names.
    for model in [
        "anthropic/claude-haiku-5.5",
        "claude-haiku-5-5",
        "claude-haiku-5-5-20261007",
        "anthropic/claude-5.5-haiku-20261007",
    ] {
        let price = find(model, Some("openai")).unwrap_or_else(|| panic!("{model}"));
        assert_eq!(price.input, usd("0.1"), "{model}");
        assert_eq!(price.output, usd("0.5"));
        assert_eq!(price.input_details["cache_read"], usd("0.01"));
    }
    assert_eq!(find("gpt-5.4-mini", None).unwrap().output, usd("4.5"));
    assert_eq!(
        find("gemini-3.5-flash-lite", Some("google_genai"))
            .unwrap()
            .input,
        usd("0.3")
    );
    assert_eq!(find("claude-haiku-5-55", None), None);
    assert_eq!(find("my-own-model", None), None);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn workspace_rows_are_listed_with_the_global_ones_only_to_their_workspace() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let other = db.workspace().await;
    #[allow(clippy::disallowed_methods)]
    let other = other.scope();
    let prices = db.meta.model_prices();
    let seeded = prices.all().await.unwrap().len();
    let before = prices.version().await.unwrap();

    let mut price = new_price("^my-model$");
    price.provider = Some("acme".to_owned());
    price
        .input_details
        .insert("cache_read".to_owned(), usd("0.015"));
    price
        .output_details
        .insert("reasoning".to_owned(), usd("1.000000001"));
    price.valid_from = Some(Timestamp::parse("2026-01-01T00:00:00Z").unwrap());
    price.priority = 7;
    let created = prices.create(&scope, &price).await.unwrap();
    assert_eq!(created.workspace_id, Some(scope.workspace_id()));
    assert_eq!(created.source, PriceSource::Api);
    assert_eq!(created.provider.as_deref(), Some("acme"));
    assert_eq!(created.input, usd("0.15"));
    assert_eq!(created.input_details, price.input_details);
    assert_eq!(created.output_details, price.output_details);
    assert_eq!(created.valid_from, price.valid_from);
    assert_eq!(created.priority, 7);
    let after = prices.version().await.unwrap();
    assert_eq!(after.rows, before.rows + 1);
    assert_eq!(after.newest, Some(created.created_at));

    // Newest first, the workspace's row among the global ones.
    let page = prices.list(&scope, 1, None).await.unwrap();
    assert_eq!(page.items, vec![created.clone()]);
    let mut seen = page.items.len();
    let mut cursor = page.next_cursor;
    while let Some(next) = cursor {
        let page = prices.list(&scope, 5, Some(&next)).await.unwrap();
        assert!(page.items.iter().all(|p| p.workspace_id.is_none()));
        seen += page.items.len();
        cursor = page.next_cursor;
    }
    assert_eq!(seen, seeded + 1);
    // Another workspace sees only the global rows.
    let theirs = prices.list(&other, 100, None).await.unwrap();
    assert_eq!(theirs.items.len(), seeded);
    assert!(theirs.items.iter().all(|p| p.id != created.id));
    assert!(matches!(
        prices.list(&scope, 5, Some("bm90LWEtY3Vyc29y")).await,
        Err(MetaError::InvalidCursor)
    ));
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn the_table_refuses_invalid_rows() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let prices = db.meta.model_prices();
    let mut empty_provider = new_price("x");
    empty_provider.provider = Some(String::new());
    assert!(matches!(
        prices.create(&scope, &empty_provider).await,
        Err(MetaError::Invalid { .. })
    ));
    let long = new_price(&"x".repeat(513));
    assert!(matches!(
        prices.create(&scope, &long).await,
        Err(MetaError::Invalid { .. })
    ));
    // A breakdown must be an object of non-negative numbers, and a global
    // row cannot come from the API (nor a workspace row from a seed).
    for statement in [
        "INSERT INTO model_prices (provider, model_pattern, input_usd_per_million, \
         output_usd_per_million, input_price_details, source) \
         VALUES (NULL, 'x', 1, 1, '{\"cache_read\": \"1\"}', 'seed')",
        "INSERT INTO model_prices (provider, model_pattern, input_usd_per_million, \
         output_usd_per_million, output_price_details, source) \
         VALUES (NULL, 'x', 1, 1, '{\"reasoning\": -1}', 'seed')",
        "INSERT INTO model_prices (provider, model_pattern, input_usd_per_million, \
         output_usd_per_million, source) VALUES (NULL, 'x', 1, 1, 'api')",
        "INSERT INTO model_prices (provider, model_pattern, input_usd_per_million, \
         output_usd_per_million, source) VALUES (NULL, 'x', -1, 1, 'seed')",
    ] {
        let result = sqlx::query(statement).execute(db.pool()).await;
        assert!(result.is_err(), "{statement}");
    }
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn imports_add_only_new_or_changed_prices() {
    let db = TestDb::new().await;
    let prices = db.meta.model_prices();
    let t0 = Timestamp::parse("2026-10-01T00:00:00Z").unwrap();
    let batch = vec![new_price("^a$"), new_price("^b$")];
    let added = prices
        .import_global(&batch, PriceSource::Openrouter, t0)
        .await
        .unwrap();
    assert_eq!(added.len(), 2);
    assert!(added.iter().all(|p| p.valid_from.is_none()
        && p.workspace_id.is_none()
        && p.source == PriceSource::Openrouter));
    // The same prices again: nothing.
    assert!(
        prices
            .import_global(&batch, PriceSource::Openrouter, t0)
            .await
            .unwrap()
            .is_empty()
    );
    // A changed price is a new row valid from the import.
    let mut changed = batch.clone();
    changed[1].output = usd("0.7");
    let t1 = Timestamp::parse("2026-10-28T00:00:00Z").unwrap();
    let added = prices
        .import_global(&changed, PriceSource::Openrouter, t1)
        .await
        .unwrap();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].model_pattern, "^b$");
    assert_eq!(added[0].valid_from, Some(t1));
    // A global row of another source does not count as imported.
    prices
        .create_global(&new_price("^c$"), PriceSource::Seed)
        .await
        .unwrap();
    let added = prices
        .import_global(&[new_price("^c$")], PriceSource::Openrouter, t1)
        .await
        .unwrap();
    assert_eq!(added.len(), 1);
    db.drop().await;
}

#[tokio::test]
#[ignore = "needs containers: just test-integration"]
async fn a_workspace_adds_at_most_its_limit_of_rows_even_concurrently() {
    let db = TestDb::new().await;
    let scope = db.scope().await;
    let other = db.workspace().await;
    #[allow(clippy::disallowed_methods)]
    let other = other.scope();
    let prices = db.meta.model_prices();
    let limit = usize::try_from(orrery_meta::MAX_WORKSPACE_PRICES).unwrap();
    // Concurrent creates cannot pass the limit together.
    let mut creates = tokio::task::JoinSet::new();
    for i in 0..limit + 20 {
        let meta = db.meta.clone();
        let price = new_price(&format!("^model-{i}$"));
        creates.spawn(async move { meta.model_prices().create(&scope, &price).await });
    }
    let results = creates.join_all().await;
    let added = results.iter().filter(|r| r.is_ok()).count();
    assert_eq!(added, limit);
    for refused in results.iter().filter_map(|r| r.as_ref().err()) {
        assert!(
            refused.violates(orrery_meta::WORKSPACE_PRICE_LIMIT),
            "{refused:?}"
        );
    }
    // Other workspaces and global rows are not limited by it.
    prices.create(&other, &new_price("^x$")).await.unwrap();
    prices
        .create_global(&new_price("^y$"), PriceSource::Seed)
        .await
        .unwrap();
    db.drop().await;
}
