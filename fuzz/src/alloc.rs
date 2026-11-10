//! The allocator of every fuzz binary: the system allocator, counted.
//!
//! AFL++ has libFuzzer's `-rss_limit_mb` (through `-m`) but no
//! `-malloc_limit_mb`, so a single allocation past [`MAX_ALLOCATION`]
//! aborts here: a decoder that trusts a length field is a crash, not a
//! slow test. The counters measure what a decoder builds, for the
//! reservation oracle of `prescan_bounds` and the bound of
//! `blob_pointer_and_payload`.

#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The largest single allocation of any target (`-malloc_limit_mb=512`).
pub const MAX_ALLOCATION: usize = 512 * 1024 * 1024;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

/// The counting allocator.
pub struct Tracking;

fn check(size: usize) {
    if size > MAX_ALLOCATION {
        // A panic here could allocate: the abort is the report.
        std::process::abort();
    }
}

fn grew(size: usize) {
    let live = LIVE.fetch_add(size, Ordering::Relaxed) + size;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

// SAFETY: every call is forwarded to `System` unchanged; the counters do
// not affect the memory returned.
unsafe impl GlobalAlloc for Tracking {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        check(layout.size());
        grew(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        check(layout.size());
        grew(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        check(new_size);
        // Counted as its size change: the allocator resizes a large block
        // by remapping it, and a small block's two copies do not matter.
        if new_size > layout.size() {
            grew(new_size - layout.size());
        } else {
            LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

/// Starts a measurement: the bytes live now, for [`peak_since`].
pub fn mark() -> usize {
    let live = LIVE.load(Ordering::Relaxed);
    PEAK.store(live, Ordering::Relaxed);
    live
}

/// The most bytes live at once since `mark`, beyond those live at `mark`.
pub fn peak_since(mark: usize) -> usize {
    PEAK.load(Ordering::Relaxed).saturating_sub(mark)
}

/// Runs `work` and returns its result with the peak of [`peak_since`].
pub fn peak_during<T>(work: impl FnOnce() -> T) -> (T, usize) {
    let start = mark();
    let result = work();
    (result, peak_since(start))
}
