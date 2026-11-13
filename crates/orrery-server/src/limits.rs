//! The process's open-file limit (architecture section 15: at most 16,384
//! connections at once).
//!
//! Containers and service managers commonly start a process with a soft
//! `RLIMIT_NOFILE` of 1,024 and a much higher hard limit. A server that keeps
//! the soft limit runs out of descriptors near a thousand connections, long
//! before its connection cap: `accept` then fails with `EMFILE`, so new
//! clients, the readiness probe and a separate metrics listener all wait
//! behind a few idle or slow peers (chaos scenario C-NET-04 held 1,135). At
//! startup orrery raises its soft limit as far as the hard limit allows, up
//! to what the cap needs; a hard limit below that is logged.

/// Descriptors to ask for: every connection of the cap, plus the same again
/// for what the requests use (store and blob connections, files, the
/// listeners and the runtime).
pub const WANTED_OPEN_FILES: u64 = 2 * 16_384;

/// The soft limit to set, if it should change: `wanted`, at most `hard`,
/// never lower than the current `soft` limit.
pub fn raised_soft_limit(soft: u64, hard: Option<u64>, wanted: u64) -> Option<u64> {
    let target = hard.map_or(wanted, |hard| wanted.min(hard));
    (target > soft).then_some(target)
}

/// Raises the soft open-file limit (Unix); logs what it did.
#[cfg(unix)]
pub fn raise_open_file_limit() {
    use rustix::process::{Resource, getrlimit, setrlimit};

    let current = getrlimit(Resource::Nofile);
    let Some(soft) = current.current else {
        return; // Unlimited already.
    };
    let Some(target) = raised_soft_limit(soft, current.maximum, WANTED_OPEN_FILES) else {
        return;
    };
    let raised = rustix::process::Rlimit {
        current: Some(target),
        maximum: current.maximum,
    };
    match setrlimit(Resource::Nofile, raised) {
        Ok(()) => tracing::info!(from = soft, to = target, "raised the open-file limit"),
        Err(err) => {
            tracing::warn!(error = %err, from = soft, "could not raise the open-file limit");
        }
    }
    if target < WANTED_OPEN_FILES {
        tracing::warn!(
            limit = target,
            wanted = WANTED_OPEN_FILES,
            "the hard open-file limit is below what the connection cap needs"
        );
    }
}

/// Nothing to raise off Unix.
#[cfg(not(unix))]
pub fn raise_open_file_limit() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_soft_limit_rises_to_what_the_cap_needs_within_the_hard_limit() {
        // A container's usual 1,024 / 524,288: up to what the cap needs.
        assert_eq!(
            raised_soft_limit(1_024, Some(524_288), WANTED_OPEN_FILES),
            Some(32_768)
        );
        // A low hard limit caps the raise.
        assert_eq!(
            raised_soft_limit(1_024, Some(4_096), WANTED_OPEN_FILES),
            Some(4_096)
        );
        // An unlimited hard limit.
        assert_eq!(
            raised_soft_limit(1_024, None, WANTED_OPEN_FILES),
            Some(32_768)
        );
        // Never lowered, never touched when already enough.
        assert_eq!(
            raised_soft_limit(65_536, Some(524_288), WANTED_OPEN_FILES),
            None
        );
        assert_eq!(
            raised_soft_limit(32_768, Some(524_288), WANTED_OPEN_FILES),
            None
        );
    }
}
