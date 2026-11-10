//! What the fuzz targets of `fuzz/` reach besides the public API: filter
//! rendering and the decoding of every cursor (feature `fuzzing`, enabled
//! by that workspace only).

use orrery_core::error::ValidationError;
use orrery_core::filter::RunFilter;
use orrery_core::ids::ProjectId;
use orrery_core::query::{RunSort, TimeRange};
use orrery_core::time::Timestamp;

use super::sql::{Params, SearchScope, compile_filter};
use crate::error::StorageError;

/// A rendered filter: its SQL and the parameters it binds, in order, as
/// JSON values.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderedFilter {
    /// The boolean SQL expression.
    pub sql: String,
    /// `(name, value)` of every bind parameter.
    pub params: Vec<(String, serde_json::Value)>,
}

/// Renders `filter` as a run query would, over one project and a time
/// range; without `search` scope, full-text nodes are refused.
pub fn render_filter(filter: &RunFilter, search: bool) -> Result<RenderedFilter, ValidationError> {
    let mut params = Params::default();
    let projects = params.projects(&[ProjectId::from_uuid(uuid::Uuid::nil())]);
    let range = TimeRange {
        from: Timestamp::from_micros(0),
        to: Timestamp::from_micros(1),
    };
    let from = params.time(range.from);
    let to = params.time(range.to);
    let scope = SearchScope {
        projects,
        from,
        to,
        range,
    };
    let sql = compile_filter(&mut params, filter, search.then_some(&scope))?;
    Ok(RenderedFilter {
        sql,
        params: params.named_values(),
    })
}

/// The cursors of every list, each decoded from `cursor` with the type of
/// its list and encoded again: `(kind, the outcome)`. A list of runs or of
/// turns has a kind for each order of its walks: its kind is the one of the
/// walk `cursor` decoded to, or of a new walk when it decodes to none. The
/// run cursor is rendered into the page condition of its own sort as well.
pub fn cursors(cursor: &str, sort: RunSort) -> Vec<(&'static str, Result<String, StorageError>)> {
    vec![
        super::query::cursor_again(cursor, sort),
        ("fb1", super::feedback::cursor_again(cursor)),
        ("cmp1", super::experiments::cursor_again(cursor)),
        ("threads1", super::threads::thread_cursor_again(cursor)),
        super::threads::turn_cursor_again(cursor),
    ]
}
