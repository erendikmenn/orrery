//! Crash points for the chaos campaign (RB H5, scenario C-OR-02).
//!
//! A failpoint names a state between two durable steps, such as "the
//! archive took the request but the trace store has not". Only a build with
//! the `failpoints` feature has them; without it every function here is a
//! no-op the compiler removes, so release binaries carry none (the test
//! image builds them in with `--features failpoints`).
//!
//! A point is armed by naming it in `ORRERY_FAILPOINTS` (comma-separated,
//! read once) or in the file `ORRERY_FAILPOINT_FILE` (default
//! `/tmp/orrery-failpoints`, one name per line or comma-separated, re-read
//! at most every 100 ms), so a runner can arm a point in a running process.
//! [`crash`] at an armed point aborts the process at once: no destructor,
//! flush or graceful shutdown runs, which for durability is a SIGKILL.
//! [`armed`] lets a caller hold the other half of a state open (for
//! example, keep the insert from starting) so the crash lands in it.

/// Archived, not yet in the trace store, not answered.
pub const ARCHIVE_DONE_INSERT_PENDING: &str = "ingest.archive_done_insert_pending";
/// In the trace store, not yet archived, not answered.
pub const INSERT_DONE_ARCHIVE_PENDING: &str = "ingest.insert_done_archive_pending";
/// Archived and stored, not answered.
pub const BOTH_DONE_BEFORE_RESPONSE: &str = "ingest.both_done_before_response";
/// Updates wait in the deferral queue (acknowledged, archived, not stored).
pub const DEFERRED_QUEUE_NONEMPTY: &str = "ingest.deferred_queue_nonempty";
/// A feedback write is archived, not yet in the trace store.
pub const FEEDBACK_ARCHIVED_BEFORE_INSERT: &str = "feedback.archived_before_insert";
/// An example write's blobs are stored, its Postgres transaction not run.
pub const DATASETS_BLOBS_WRITTEN_BEFORE_COMMIT: &str = "datasets.blobs_written_before_commit";
/// The rule scheduler read a page of runs, before enqueueing its jobs.
pub const SCHEDULER_PAGE_READ_BEFORE_ENQUEUE: &str = "scheduler.page_read_before_enqueue";
/// A lease transaction marked its jobs, before it commits.
pub const QUEUE_LEASE_LOCKED_BEFORE_COMMIT: &str = "queue.lease_locked_before_commit";
/// The LLM proxy has the provider's answer, the call's rate limits and
/// usage are not settled, nothing is answered.
pub const PROXY_PROVIDER_ANSWERED_BEFORE_SETTLE: &str = "proxy.provider_answered_before_settle";
/// Shutdown is storing the writer's queued writes.
pub const SHUTDOWN_FLUSHING_BUFFERS: &str = "shutdown.flushing_buffers";
/// A replay stored part of a workspace.
pub const REPLAY_MID_WORKSPACE: &str = "replay.mid_workspace";

/// Every point, the eleven of RB H5 that C-OR-02 crashes at.
pub const ALL: [&str; 11] = [
    ARCHIVE_DONE_INSERT_PENDING,
    INSERT_DONE_ARCHIVE_PENDING,
    BOTH_DONE_BEFORE_RESPONSE,
    DEFERRED_QUEUE_NONEMPTY,
    FEEDBACK_ARCHIVED_BEFORE_INSERT,
    DATASETS_BLOBS_WRITTEN_BEFORE_COMMIT,
    SCHEDULER_PAGE_READ_BEFORE_ENQUEUE,
    QUEUE_LEASE_LOCKED_BEFORE_COMMIT,
    PROXY_PROVIDER_ANSWERED_BEFORE_SETTLE,
    SHUTDOWN_FLUSHING_BUFFERS,
    REPLAY_MID_WORKSPACE,
];

/// Whether `name` is listed in `list` (comma or newline separated).
pub fn listed(list: &str, name: &str) -> bool {
    list.split([',', '\n'])
        .map(str::trim)
        .any(|entry| !entry.is_empty() && entry == name)
}

#[cfg(feature = "failpoints")]
mod armed_points {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    const DEFAULT_FILE: &str = "/tmp/orrery-failpoints";
    const REFRESH: Duration = Duration::from_millis(100);

    fn from_environment() -> &'static str {
        static POINTS: OnceLock<String> = OnceLock::new();
        POINTS.get_or_init(|| std::env::var("ORRERY_FAILPOINTS").unwrap_or_default())
    }

    fn from_file() -> String {
        static CACHE: Mutex<Option<(Instant, String)>> = Mutex::new(None);
        let Ok(mut cache) = CACHE.lock() else {
            return String::new();
        };
        if let Some((read_at, text)) = cache.as_ref()
            && read_at.elapsed() < REFRESH
        {
            return text.clone();
        }
        let path =
            std::env::var("ORRERY_FAILPOINT_FILE").unwrap_or_else(|_| DEFAULT_FILE.to_owned());
        let text = std::fs::read_to_string(path).unwrap_or_default();
        *cache = Some((Instant::now(), text.clone()));
        text
    }

    pub fn armed(name: &str) -> bool {
        super::listed(from_environment(), name) || super::listed(&from_file(), name)
    }
}

/// Whether the failpoint `name` is armed; always false without the feature.
#[inline]
pub fn armed(name: &str) -> bool {
    #[cfg(feature = "failpoints")]
    {
        armed_points::armed(name)
    }
    #[cfg(not(feature = "failpoints"))]
    {
        let _ = name;
        false
    }
}

/// Aborts the process if the failpoint `name` is armed.
#[inline]
pub fn crash(name: &str) {
    if armed(name) {
        // Written straight to stderr: the logger may not flush before abort.
        eprintln!("failpoint {name}: aborting the process");
        std::process::abort();
    }
}

/// Never finishes if the failpoint `name` is armed: keeps one half of a
/// two-part write from starting, so the crash at the other half lands
/// between the two. Without the feature it is a ready future that keeps
/// nothing of `name`, so a default build holds no point's name.
#[inline]
pub fn hold(name: &str) -> impl Future<Output = ()> + Send + 'static {
    #[cfg(feature = "failpoints")]
    {
        let armed = armed(name);
        async move {
            if armed {
                std::future::pending::<()>().await;
            }
        }
    }
    #[cfg(not(feature = "failpoints"))]
    {
        let _ = name;
        std::future::ready(())
    }
}

/// Whether this build has failpoints (the `failpoints` feature).
pub const COMPILED: bool = cfg!(feature = "failpoints");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_is_armed_only_by_its_exact_name() {
        assert!(listed("a.b,c.d", "c.d"));
        assert!(listed("a.b\nc.d\n", "a.b"));
        assert!(listed(" a.b , c.d ", "a.b"));
        assert!(!listed("a.bc", "a.b"));
        assert!(!listed("", "a.b"));
        assert!(!listed(",,", ""));
    }

    #[test]
    fn the_eleven_points_of_rb_h5_have_distinct_names() {
        let names: std::collections::HashSet<_> = ALL.into_iter().collect();
        assert_eq!(names.len(), 11);
        assert!(names.contains("proxy.provider_answered_before_settle"));
        for name in ALL {
            assert!(!listed("", name));
            assert!(listed(name, name), "{name}");
        }
    }

    #[test]
    fn without_the_feature_nothing_is_armed() {
        if !COMPILED {
            assert!(!armed("ingest.archive_done_insert_pending"));
            crash("ingest.archive_done_insert_pending");
        }
    }
}
