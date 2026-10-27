//! The memory budget of requests in flight.
//!
//! Every request holds what it reads and decodes until it is
//! acknowledged: its raw body (the archive stores it as received) and its
//! decoded JSON. A request reserves budget for those bytes as it reads
//! them, waiting up to [`MemoryBudget::wait`] for space; a request that
//! cannot get it is answered 429 with `Retry-After`, so the process's
//! memory stays bounded however many clients send at once. The
//! reservation is released when the request ends.

use std::sync::Arc;
use std::time::Duration;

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
    permits: u32,
    wait: Duration,
}

impl MemoryBudget {
    /// A budget of `bytes`; a request waits at most `wait` for space.
    pub fn new(bytes: usize, wait: Duration) -> Self {
        let permits = u32::try_from(bytes.div_ceil(PERMIT_BYTES).max(1)).unwrap_or(u32::MAX);
        Self {
            semaphore: Arc::new(Semaphore::new(permits as usize)),
            permits,
            wait,
        }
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
    /// when no space frees up in time, and with
    /// [`IngestError::BodyTooLarge`] for more than the whole budget.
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
        let acquire = Arc::clone(&self.budget.semaphore).acquire_many_owned(more);
        let permit = match tokio::time::timeout(self.budget.wait, acquire).await {
            Ok(Ok(permit)) => permit,
            Ok(Err(_)) => return Err(IngestError::Unavailable("ingest")),
            Err(_) => return Err(IngestError::Overloaded),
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
}
