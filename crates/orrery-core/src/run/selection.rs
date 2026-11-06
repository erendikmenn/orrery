//! Stable identity selection within one authenticated workspace.
use crate::{
    ids::{ProjectId, RunId, TraceId},
    time::Timestamp,
};
use std::cmp::Reverse;

/// Greater ranks win; the final full-identity tie goes to the smallest tuple.
pub type IdentityPreference = (
    bool,
    Timestamp,
    Reverse<(ProjectId, TraceId, RunId, Timestamp)>,
);

/// Prefer a normalized start, then newest receive time, then smallest identity.
/// Workspace is constant within every legal candidate set. UUID `Ord` compares
/// network bytes and timestamps compare signed Unix microseconds.
pub const fn identity_preference(
    project: ProjectId,
    trace: TraceId,
    run: RunId,
    start: Timestamp,
    has_start: bool,
    received: Timestamp,
) -> IdentityPreference {
    (has_start, received, Reverse((project, trace, run, start)))
}
