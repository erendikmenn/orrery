//! The model prices of ingest (`docs/contracts/data-model.md` section 9).
//!
//! Every price row is kept in memory as a [`PriceBook`], so computing an
//! event's cost costs no Postgres round trip. Rows are only ever added, so
//! the book prices an event exactly as of its receive time whatever was
//! added since. The book is reloaded when the table's fingerprint (row
//! count and newest `created_at`) changes, checked every
//! [`crate::IngestConfig::price_refresh_interval`], and at once when this
//! process adds a price ([`crate::Ingest::reload_prices`]).
//!
//! A reload reads the rows created since shortly before the newest one
//! loaded and compiles only those it does not hold ([`PriceBook::with`]);
//! when the book then holds fewer rows than the table, it reads and
//! compiles every row. Patterns compile on the blocking pool, never on a
//! runtime worker.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use orrery_core::pricing::{ModelPrice, PriceBook};
use orrery_core::time::Timestamp;
use orrery_meta::{MetaError, MetaStore, PriceTableVersion};
use tokio::sync::{Mutex, Notify};

/// How long before the newest loaded row a reload looks for rows it does
/// not hold: a row's `created_at` is its transaction's start, so rows
/// may commit out of that order, but not minutes apart.
const RELOAD_OVERLAP_MICROS: i64 = 10 * 60 * 1_000_000;

/// The earliest `created_at` a reload reads, given the newest it holds.
const fn reload_start(newest: Timestamp) -> Timestamp {
    newest.saturating_add_micros(-RELOAD_OVERLAP_MICROS)
}

/// Builds `book` with `rows` added (`None`: a book of `rows` alone) on
/// the blocking pool: compiling patterns takes CPU time.
async fn build(
    book: Option<Arc<PriceBook>>,
    rows: Vec<ModelPrice>,
) -> Result<PriceBook, MetaError> {
    tokio::task::spawn_blocking(move || match book {
        Some(book) => book.with(rows),
        None => PriceBook::new(rows),
    })
    .await
    .map_err(|_| MetaError::Corrupt("compiling the model prices failed"))
}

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
        let prices = self.meta.model_prices();
        let mut book = None;
        if let Some(newest) = version.and_then(|loaded| loaded.newest) {
            let added = prices.created_since(reload_start(newest)).await?;
            let grown = build(Some(self.book()), added).await?;
            // A row committed late, outside the overlap, is missed:
            // then every row is read.
            if i64::try_from(grown.built_from()).unwrap_or(i64::MAX) >= current.rows {
                book = Some(grown);
            }
        }
        let book = match book {
            Some(book) => book,
            None => build(None, prices.all().await?).await?,
        };
        let book = Arc::new(book);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reload_reads_from_ten_minutes_before_the_newest_row() {
        let newest = Timestamp::parse("2026-10-27T12:00:00Z").unwrap();
        assert_eq!(
            reload_start(newest),
            Timestamp::parse("2026-10-27T11:50:00Z").unwrap()
        );
    }
}
