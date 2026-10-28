//! The model prices of ingest (`docs/contracts/data-model.md` section 9).
//!
//! Every price row is kept in memory as a [`PriceBook`], so computing an
//! event's cost costs no Postgres round trip. Rows are only ever added, so
//! the book prices an event exactly as of its receive time whatever was
//! added since. The book is reloaded when the table's fingerprint (row
//! count and newest `created_at`) changes, checked every
//! [`crate::IngestConfig::price_refresh_interval`], and at once when this
//! process adds a price ([`crate::Ingest::reload_prices`]).

use std::sync::{Arc, RwLock};
use std::time::Duration;

use orrery_core::pricing::PriceBook;
use orrery_meta::{MetaError, MetaStore, PriceTableVersion};
use tokio::sync::{Mutex, Notify};

/// The cached price book and the fingerprint it was loaded at.
#[derive(Debug)]
pub struct PriceCache {
    meta: MetaStore,
    book: RwLock<Arc<PriceBook>>,
    /// The fingerprint of the loaded rows; held while reloading, so
    /// reloads do not overlap.
    version: Mutex<Option<PriceTableVersion>>,
}

impl PriceCache {
    /// An empty cache over `meta`; nothing is priced until it is loaded.
    pub fn new(meta: MetaStore) -> Self {
        Self {
            meta,
            book: RwLock::new(Arc::new(PriceBook::default())),
            version: Mutex::new(None),
        }
    }

    /// The current book.
    pub fn book(&self) -> Arc<PriceBook> {
        self.book
            .read()
            .map_or_else(|_| Arc::new(PriceBook::default()), |book| Arc::clone(&book))
    }

    /// Loads every row, whatever the fingerprint; returns their number.
    pub async fn reload(&self) -> Result<usize, MetaError> {
        let mut version = self.version.lock().await;
        self.load(&mut version).await
    }

    /// Loads the rows when the table changed since the last load; returns
    /// whether it did.
    pub async fn refresh(&self) -> Result<bool, MetaError> {
        let mut version = self.version.lock().await;
        let current = self.meta.model_prices().version().await?;
        if *version == Some(current) {
            return Ok(false);
        }
        self.load(&mut version).await?;
        Ok(true)
    }

    async fn load(&self, version: &mut Option<PriceTableVersion>) -> Result<usize, MetaError> {
        // The fingerprint is read first: a row added during the load makes
        // the next refresh load again.
        let current = self.meta.model_prices().version().await?;
        let rows = self.meta.model_prices().all().await?;
        let book = Arc::new(PriceBook::new(rows));
        let loaded = book.len();
        if let Ok(mut held) = self.book.write() {
            *held = book;
        }
        *version = Some(current);
        tracing::debug!(rows = loaded, "model prices loaded");
        Ok(loaded)
    }
}

/// Refreshes `cache` every `interval` until `stop` is notified.
pub(crate) async fn refresh_loop(cache: Arc<PriceCache>, interval: Duration, stop: Arc<Notify>) {
    let mut ticks = tokio::time::interval(interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticks.tick() => {
                if let Err(err) = cache.refresh().await {
                    tracing::warn!(error = %err, "model prices could not be refreshed; the loaded ones stay in use");
                }
            }
            () = stop.notified() => break,
        }
    }
}
