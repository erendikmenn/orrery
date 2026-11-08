//! The memory budget of requests in flight.
//!
//! Every request holds what it reads and decodes until it is
//! acknowledged: its raw body (the archive stores it as received), its
//! decoded body and what that decodes into. A request reserves budget for
//! those bytes as it reads and decodes them, waiting up to
//! [`MemoryBudget::wait`] for space; a request that cannot get it is
//! answered 429 with `Retry-After`, so the process's memory stays bounded
//! however many clients send at once. The reservation is released when
//! the request ends.
//!
//! **No livelock.** A request grows its reservation while it holds what it
//! has already reserved. If every request waited for more while holding
//! its part, a budget shared by more demand than it holds would leave all
//! of them waiting for each other until they all failed. So a request
//! that holds nothing waits in line (the semaphore is fair), but at most
//! one request at a time waits for more while holding budget: any other
//! request that would have to fails at once with
//! [`IngestError::Overloaded`] and releases what it holds, which lets the
//! waiting one finish.

use std::sync::Arc;
use std::time::Duration;

use orrery_core::metrics::{BudgetLabels, gauge_value, metrics};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::error::IngestError;

/// Budget accounting unit.
const PERMIT_BYTES: usize = 1_024;
/// Reservations grow in steps of at least this many bytes, so a request
/// that streams its body does not take the semaphore once per chunk.
const STEP_BYTES: usize = 1024 * 1024;

/// A byte budget shared by every request of the process.
#[derive(Clone, Debug)]
pub struct MemoryBudget {
    semaphore: Arc<Semaphore>,
    /// The one turn to wait for more while holding budget.
    growing: Arc<Semaphore>,
    permits: u32,
    wait: Duration,
    /// The `budget` label of its metrics.
    name: &'static str,
}

impl MemoryBudget {
    /// A budget of `bytes`; a request waits at most `wait` for space. Its
    /// metrics are labelled `ingest` unless [`MemoryBudget::named`].
    pub fn new(bytes: usize, wait: Duration) -> Self {
        let permits = u32::try_from(bytes.div_ceil(PERMIT_BYTES).max(1)).unwrap_or(u32::MAX);
        Self {
            semaphore: Arc::new(Semaphore::new(permits as usize)),
            growing: Arc::new(Semaphore::new(1)),
            permits,
            wait,
            name: "ingest",
        }
    }

    /// The budget with its metrics labelled `name`.
    #[must_use]
    pub const fn named(mut self, name: &'static str) -> Self {
        self.name = name;
        self
    }

    /// Sets the budget's gauges (its size and the bytes reserved); called
    /// when the metrics are scraped.
    pub fn record_gauges(&self) {
        let m = metrics();
        let labels = BudgetLabels { budget: self.name };
        m.budget_bytes
            .get_or_create(&labels)
            .set(gauge_value(self.bytes()));
        m.budget_reserved_bytes
            .get_or_create(&labels)
            .set(gauge_value(self.bytes().saturating_sub(self.available())));
    }

    /// Counts a request refused for lack of room.
    fn rejected(&self) -> IngestError {
        metrics()
            .budget_rejections
            .get_or_create(&BudgetLabels { budget: self.name })
            .inc();
        IngestError::Overloaded
    }

    /// The total budget in bytes.
    pub fn bytes(&self) -> usize {
        self.permits as usize * PERMIT_BYTES
    }

    /// Bytes not reserved by any request.
    pub fn available(&self) -> usize {
        self.semaphore.available_permits() * PERMIT_BYTES
    }

    /// How long a request waits for space.
    pub const fn wait(&self) -> Duration {
        self.wait
    }

    /// An empty reservation of this budget.
    pub fn reservation(&self) -> Reservation {
        Reservation {
            budget: self.clone(),
            permit: None,
            reserved: 0,
        }
    }
}

/// The bytes one request has reserved; released on drop.
#[derive(Debug)]
pub struct Reservation {
    budget: MemoryBudget,
    permit: Option<OwnedSemaphorePermit>,
    reserved: usize,
}

impl Reservation {
    /// Bytes reserved.
    pub const fn reserved(&self) -> usize {
        self.reserved
    }

    /// Makes sure at least `total` bytes are reserved, waiting for space
    /// up to the budget's wait. Fails with [`IngestError::Overloaded`]
    /// when no space frees up in time, or at once when it holds budget,
    /// has to wait for more and another request already waits so; and
    /// with [`IngestError::BodyTooLarge`] for more than the whole budget.
    pub async fn ensure(&mut self, total: usize) -> Result<(), IngestError> {
        if total <= self.reserved {
            return Ok(());
        }
        let limit = self.budget.bytes();
        if total > limit {
            return Err(IngestError::BodyTooLarge { limit });
        }
        let target = total.max(self.reserved + STEP_BYTES).min(limit);
        let have = self.reserved / PERMIT_BYTES;
        let want = target.div_ceil(PERMIT_BYTES);
        let more = u32::try_from(want - have).map_err(|_| IngestError::BodyTooLarge { limit })?;
        let semaphore = &self.budget.semaphore;
        let permit = match Arc::clone(semaphore).try_acquire_many_owned(more) {
            Ok(permit) => permit,
            Err(tokio::sync::TryAcquireError::Closed) => {
                return Err(IngestError::Unavailable("ingest"));
            }
            Err(tokio::sync::TryAcquireError::NoPermits) => {
                // Waiting while holding budget: one request at a time.
                let _turn = if self.permit.is_some() {
                    Some(
                        Arc::clone(&self.budget.growing)
                            .try_acquire_owned()
                            .map_err(|_| self.budget.rejected())?,
                    )
                } else {
                    None
                };
                let acquire = Arc::clone(semaphore).acquire_many_owned(more);
                match tokio::time::timeout(self.budget.wait, acquire).await {
                    Ok(Ok(permit)) => permit,
                    Ok(Err(_)) => return Err(IngestError::Unavailable("ingest")),
                    Err(_) => return Err(self.budget.rejected()),
                }
            }
        };
        match &mut self.permit {
            Some(held) => held.merge(permit),
            None => self.permit = Some(permit),
        }
        self.reserved = want * PERMIT_BYTES;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1024 * 1024;

    #[tokio::test]
    async fn reservations_grow_in_steps_and_release_on_drop() {
        let budget = MemoryBudget::new(8 * MIB, Duration::from_millis(50));
        assert_eq!(budget.bytes(), 8 * MIB);
        let mut a = budget.reservation();
        a.ensure(10).await.unwrap();
        assert_eq!(a.reserved(), MIB);
        a.ensure(MIB).await.unwrap();
        assert_eq!(a.reserved(), MIB);
        a.ensure(MIB + 1).await.unwrap();
        assert_eq!(a.reserved(), 2 * MIB);
        assert_eq!(budget.available(), 6 * MIB);
        drop(a);
        assert_eq!(budget.available(), 8 * MIB);
    }

    #[tokio::test]
    async fn a_full_budget_overloads_after_the_wait() {
        let budget = MemoryBudget::new(2 * MIB, Duration::from_millis(20));
        let mut a = budget.reservation();
        a.ensure(2 * MIB).await.unwrap();
        let mut b = budget.reservation();
        assert!(matches!(b.ensure(1).await, Err(IngestError::Overloaded)));
        // Space that frees up while waiting is taken.
        let waiter = tokio::spawn(async move {
            let mut c = budget.reservation();
            c.ensure(MIB).await.map(|()| c.reserved())
        });
        tokio::time::sleep(Duration::from_millis(5)).await;
        drop(a);
        assert_eq!(waiter.await.unwrap().unwrap(), MIB);
    }

    #[tokio::test]
    async fn requests_that_hold_budget_never_all_wait_for_each_other() {
        // Two requests hold half the budget each and both need more: if
        // both waited, neither would get it before the wait ran out.
        let budget = MemoryBudget::new(4 * MIB, Duration::from_secs(2));
        let mut a = budget.reservation();
        let mut b = budget.reservation();
        a.ensure(2 * MIB).await.unwrap();
        b.ensure(2 * MIB).await.unwrap();
        let started = std::time::Instant::now();
        let a_grows = tokio::spawn(async move { a.ensure(3 * MIB).await.map(|()| a) });
        tokio::time::sleep(Duration::from_millis(20)).await;
        // The second one to need more while holding gives up at once...
        assert!(matches!(
            b.ensure(3 * MIB).await,
            Err(IngestError::Overloaded)
        ));
        assert!(started.elapsed() < Duration::from_secs(1));
        // ...and what it releases lets the first one finish.
        drop(b);
        let a = a_grows.await.unwrap().unwrap();
        assert_eq!(a.reserved(), 3 * MIB);
        assert!(started.elapsed() < Duration::from_secs(1));
        // A request that holds nothing still waits in line.
        let waiter = tokio::spawn({
            let budget = budget.clone();
            async move {
                let mut c = budget.reservation();
                c.ensure(2 * MIB).await.map(|()| c.reserved())
            }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(a);
        assert_eq!(waiter.await.unwrap().unwrap(), 2 * MIB);
    }

    #[tokio::test]
    async fn more_than_the_whole_budget_is_too_large() {
        let budget = MemoryBudget::new(MIB, Duration::from_millis(5));
        let mut a = budget.reservation();
        assert!(matches!(
            a.ensure(MIB + 1).await,
            Err(IngestError::BodyTooLarge { limit }) if limit == MIB
        ));
        // A step never asks for more than the budget.
        a.ensure(MIB).await.unwrap();
        assert_eq!(a.reserved(), MIB);
    }

    #[tokio::test]
    async fn gauges_show_the_size_and_the_bytes_reserved() {
        // A label of its own: no other test moves these gauges.
        let budget = MemoryBudget::new(4 * MIB, Duration::from_millis(5)).named("gauge-test");
        let labels = BudgetLabels {
            budget: "gauge-test",
        };
        let size = || metrics().budget_bytes.get_or_create(&labels).get();
        let reserved = || metrics().budget_reserved_bytes.get_or_create(&labels).get();
        budget.record_gauges();
        assert_eq!((size(), reserved()), (4 << 20, 0));
        let mut a = budget.reservation();
        a.ensure(1).await.unwrap();
        budget.record_gauges();
        assert_eq!((size(), reserved()), (4 << 20, 1 << 20));
        drop(a);
        budget.record_gauges();
        assert_eq!(reserved(), 0);
    }
}
