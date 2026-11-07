//! The fuzz targets of `fuzz/README.md`: every target is a
//! `run(&[u8])` function here, driven by AFL++ through a small binary
//! under `src/bin/`, and replayed over its corpus by plain `cargo test`.
//!
//! A target panics (or aborts, past the allocation limit) when an oracle
//! fails; returning means the input was handled within the contract.

use std::cell::OnceCell;
use std::future::Future;

pub mod alloc;
pub mod otlp;
pub mod targets;

#[global_allocator]
static ALLOCATOR: alloc::Tracking = alloc::Tracking;

/// Makes this process skip core dumps. A machine whose `core_pattern` pipes
/// to a crash reporter holds every crash for seconds, which AFL++ records as a
/// hang and pays for in speed; the setting is the process's own, not the
/// host's.
#[allow(unsafe_code)]
pub fn no_core_dumps() {
    // SAFETY: `prctl(PR_SET_DUMPABLE, 0)` reads no memory.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0);
    }
}

thread_local! {
    static RUNTIME: OnceCell<tokio::runtime::Runtime> = const { OnceCell::new() };
}

/// Runs `future` on this thread's runtime: one thread plus the blocking
/// pool, built once per process so a persistent AFL++ loop does not pay
/// for it on every input.
pub fn block_on<F: Future>(future: F) -> F::Output {
    RUNTIME.with(|cell| {
        cell.get_or_init(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime")
        })
        .block_on(future)
    })
}

#[cfg(test)]
mod replay {
    use std::path::Path;

    /// Every committed corpus input still satisfies its target's oracles:
    /// the "corpus replayed as a regression" tier of the fuzz budgets.
    #[test]
    fn corpora_replay_clean() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus");
        let mut replayed = 0;
        for (name, run) in crate::targets::ALL {
            let dir = root.join(name);
            let entries = std::fs::read_dir(&dir)
                .unwrap_or_else(|err| panic!("corpus of {name} at {}: {err}", dir.display()));
            for entry in entries {
                let path = entry.unwrap().path();
                run(&std::fs::read(&path).unwrap());
                replayed += 1;
            }
        }
        assert!(replayed >= crate::targets::ALL.len());
    }
}
