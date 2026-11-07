//! Trace trees for the trace view and waterfall (`api/openapi.yaml`,
//! `TraceTree`; `docs/contracts/data-model.md` sections 5.5 and 6).
//!
//! A storage engine returns the payload-free skeletons of a trace's runs;
//! [`build_trace_tree`] orders them depth first, derives `dotted_order` for
//! runs that have none stored (OTLP runs), computes depths, and hangs runs
//! whose parent has not arrived under placeholders. Children may arrive
//! before their parents, and a parent may never arrive (its process
//! crashed), so the tree never assumes completeness.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::dotted_order::{DottedOrder, SEGMENT_LEN, segment_text};
use crate::ids::{ProjectId, RunId, TraceId};
use crate::rollup::{UsageNode, rollups};
use crate::run::{RunStatus, RunType, identity_preference};
use crate::time::Timestamp;
use crate::usage::{CostUsage, TokenUsage, Usd, counts_toward_totals};

/// The most bytes of derived `dotted_order` text one tree may hold. A
/// degenerate trace (a chain thousands of runs deep) would otherwise need
/// quadratic memory; beyond the budget, a derived `dotted_order` is the
/// run's own segment only (the order and depth stay exact).
pub const MAX_DERIVED_DOTTED_ORDER_BYTES: usize = 32 * 1024 * 1024;

/// A run's skeleton as an engine returns it.
#[derive(Clone, Debug, PartialEq)]
pub struct SkeletonRow {
    /// The run id.
    pub id: RunId,
    /// The parent run.
    pub parent_run_id: Option<RunId>,
    /// The project.
    pub project_id: ProjectId,
    /// Display name.
    pub name: Option<String>,
    /// Run type.
    pub run_type: Option<RunType>,
    /// Derived status.
    pub status: RunStatus,
    /// Identity start time.
    pub start_time: Timestamp,
    /// End time.
    pub end_time: Option<Timestamp>,
    /// Latency.
    pub latency_ms: Option<f64>,
    /// Stored `dotted_order` (LangSmith runs).
    pub dotted_order: Option<String>,
    /// Total tokens.
    pub total_tokens: Option<u64>,
    /// Total cost.
    pub total_cost: Option<Usd>,
    /// Model.
    pub model: Option<String>,
    /// Whether this identity has a normalized start.
    pub has_start: bool,
    /// Latest receive time for stable conflicting-identity selection.
    pub last_received_at: Timestamp,
    /// Storage may already have selected a winner from conflicting identities.
    pub identity_conflict: bool,
}

/// A payload-free run of a trace tree.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunSkeleton {
    /// The run id.
    pub id: RunId,
    /// The parent run.
    pub parent_run_id: Option<RunId>,
    /// The project.
    pub project_id: ProjectId,
    /// Display name.
    pub name: Option<String>,
    /// Run type.
    pub run_type: Option<RunType>,
    /// Derived status.
    pub status: RunStatus,
    /// Start time.
    pub start_time: Timestamp,
    /// End time.
    pub end_time: Option<Timestamp>,
    /// Latency.
    pub latency_ms: Option<f64>,
    /// Stored for LangSmith runs, derived from the parent chain otherwise.
    pub dotted_order: String,
    /// Depth in the tree (0 for roots and placeholders without a parent).
    pub depth: u32,
    /// Total tokens.
    pub total_tokens: Option<u64>,
    /// Total cost.
    pub total_cost: Option<Usd>,
    /// Model.
    pub model: Option<String>,
    /// A parent that is referenced but has not arrived.
    pub placeholder: bool,
    /// Parent in the rendered spanning forest; stored parent remains separate.
    #[serde(default)]
    pub rendered_parent_run_id: Option<RunId>,
    /// This run is a member of a stored parent cycle.
    #[serde(default)]
    pub cycle: bool,
    /// Multiple immutable identities competed for this run in this trace.
    #[serde(default)]
    pub identity_conflict: bool,
}

/// A trace as a tree of skeletons.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceTree {
    /// The trace.
    pub trace_id: TraceId,
    /// Runs and placeholders in `dotted_order` order (depth first, siblings
    /// by start time and id).
    pub runs: Vec<RunSkeleton>,
    /// Number of stored runs in the trace (can exceed the runs returned
    /// when an engine caps very large traces).
    pub run_count: u64,
    /// Sum of tokens over model runs.
    pub total_tokens: Option<u64>,
    /// Sum of cost over model runs.
    pub total_cost: Option<Usd>,
    /// Earliest run start.
    pub start_time: Option<Timestamp>,
    /// Latest run end.
    pub end_time: Option<Timestamp>,
}

struct Node {
    skeleton: RunSkeleton,
    parent: Option<RunId>,
    stored: Option<String>,
}

fn placeholder(
    id: RunId,
    parent: Option<RunId>,
    project_id: ProjectId,
    start_time: Timestamp,
) -> Node {
    Node {
        skeleton: RunSkeleton {
            id,
            parent_run_id: parent,
            project_id,
            name: None,
            run_type: None,
            status: RunStatus::Pending,
            start_time,
            end_time: None,
            latency_ms: None,
            dotted_order: String::new(),
            depth: 0,
            total_tokens: None,
            total_cost: None,
            model: None,
            placeholder: true,
            rendered_parent_run_id: parent,
            cycle: false,
            identity_conflict: false,
        },
        parent,
        stored: None,
    }
}

/// The rollups of a trace's skeletons: each shows its subtree's usage (a
/// root its trace's totals), like every run read
/// (`docs/contracts/langsmith-compat.md` section 9.1).
fn skeleton_rollups(rows: &[SkeletonRow]) -> HashMap<RunId, crate::rollup::Rollup> {
    rollups(
        &rows
            .iter()
            .map(|row| UsageNode {
                run_id: row.id,
                parent_run_id: row.parent_run_id,
                dotted_order: row.dotted_order.clone(),
                run_type: row.run_type.as_ref().map(|t| t.as_str().to_owned()),
                tokens: TokenUsage {
                    total_tokens: row.total_tokens,
                    ..TokenUsage::default()
                },
                cost: CostUsage {
                    total_cost: row.total_cost,
                    ..CostUsage::default()
                },
            })
            .collect::<Vec<_>>(),
    )
}

fn selected_rows(trace: TraceId, rows: Vec<SkeletonRow>) -> Vec<SkeletonRow> {
    let rank = |r: &SkeletonRow| {
        identity_preference(
            r.project_id,
            trace,
            r.id,
            r.start_time,
            r.has_start,
            r.last_received_at,
        )
    };
    let mut selected: HashMap<RunId, SkeletonRow> = HashMap::new();
    for mut row in rows {
        if let Some(kept) = selected.get_mut(&row.id) {
            let conflict = kept.identity_conflict
                || row.identity_conflict
                || (kept.project_id, kept.start_time) != (row.project_id, row.start_time);
            if rank(&row) > rank(kept) {
                row.identity_conflict = conflict;
                *kept = row;
            } else {
                kept.identity_conflict = conflict;
            }
        } else {
            selected.insert(row.id, row);
        }
    }
    selected.into_values().collect()
}

/// Placeholders for every missing ancestor a stored `dotted_order` names
/// (their start times are known exactly). Stored orders can disagree on an
/// ancestor and arrive in hash order, so the smallest claim wins: every read
/// renders the same forest.
fn add_stored_ancestors(
    nodes: &mut HashMap<RunId, Node>,
    stored_orders: &[(DottedOrder, ProjectId)],
) {
    for (stored, project_id) in stored_orders {
        let ancestors = stored.ancestors();
        for (index, segment) in ancestors.iter().enumerate() {
            let parent = index
                .checked_sub(1)
                .and_then(|i| ancestors.get(i))
                .map(|parent| parent.run_id);
            let claimed = || placeholder(segment.run_id, parent, *project_id, segment.start_time);
            nodes
                .entry(segment.run_id)
                .and_modify(|node| {
                    let held = (
                        node.skeleton.start_time,
                        node.skeleton.project_id,
                        node.parent,
                    );
                    if node.skeleton.placeholder && (segment.start_time, *project_id, parent) < held
                    {
                        *node = claimed();
                    }
                })
                .or_insert_with(claimed);
        }
    }
}

/// Builds the tree of a trace from the skeletons of its stored runs.
/// `run_count` is the number of stored runs (at least `rows.len()`).
pub fn build_trace_tree(trace_id: TraceId, rows: Vec<SkeletonRow>, run_count: u64) -> TraceTree {
    let rows = selected_rows(trace_id, rows);
    let totals = Totals::of(&rows);
    let real_count = u64::try_from(rows.len()).unwrap_or(u64::MAX);
    let rolled = skeleton_rollups(&rows);

    let mut nodes: HashMap<RunId, Node> = HashMap::with_capacity(rows.len());
    let mut order: Vec<RunId> = Vec::with_capacity(rows.len());
    let mut stored_orders = Vec::new();
    for row in rows {
        if nodes.contains_key(&row.id) {
            continue;
        }
        let stored = row
            .dotted_order
            .as_deref()
            .and_then(|text| DottedOrder::parse(text).ok())
            .filter(|parsed| parsed.run_id() == row.id);
        let parent = row
            .parent_run_id
            .or_else(|| stored.as_ref().and_then(DottedOrder::parent_run_id));
        if let Some(parsed) = stored.as_ref() {
            stored_orders.push((parsed.clone(), row.project_id));
        }
        order.push(row.id);
        nodes.insert(
            row.id,
            Node {
                skeleton: RunSkeleton {
                    id: row.id,
                    parent_run_id: row.parent_run_id,
                    project_id: row.project_id,
                    name: row.name,
                    run_type: row.run_type,
                    status: row.status,
                    start_time: row.start_time,
                    end_time: row.end_time,
                    latency_ms: row.latency_ms,
                    dotted_order: String::new(),
                    depth: 0,
                    total_tokens: rolled.get(&row.id).and_then(|r| r.tokens.total_tokens),
                    total_cost: rolled.get(&row.id).and_then(|r| r.cost.total_cost),
                    model: row.model,
                    placeholder: false,
                    rendered_parent_run_id: parent,
                    cycle: false,
                    identity_conflict: row.identity_conflict,
                },
                parent,
                stored: stored.map(|s| s.to_text()),
            },
        );
    }

    add_stored_ancestors(&mut nodes, &stored_orders);
    // A placeholder for every other missing parent, starting with its
    // earliest child.
    let missing: Vec<(RunId, ProjectId, Timestamp)> = order
        .iter()
        .filter_map(|id| {
            let node = nodes.get(id)?;
            let parent = node.parent?;
            (!nodes.contains_key(&parent)).then_some((
                parent,
                node.skeleton.project_id,
                node.skeleton.start_time,
            ))
        })
        .collect();
    for (parent, project_id, start_time) in missing {
        nodes
            .entry(parent)
            .and_modify(|node| {
                if (start_time, project_id) < (node.skeleton.start_time, node.skeleton.project_id) {
                    node.skeleton.start_time = start_time;
                    node.skeleton.project_id = project_id;
                }
            })
            .or_insert_with(|| placeholder(parent, None, project_id, start_time));
    }

    let runs = flatten(nodes);
    TraceTree {
        trace_id,
        runs,
        run_count: run_count.max(real_count),
        total_tokens: totals.tokens,
        total_cost: totals.cost,
        start_time: totals.start_time,
        end_time: totals.end_time,
    }
}

/// Find cycles in the parent functional graph in O(nodes + edges), then cut
/// only the displayed incoming edge of each cycle's smallest member.
fn break_cycles(nodes: &mut HashMap<RunId, Node>) {
    let mut done = HashSet::with_capacity(nodes.len());
    let starts: Vec<_> = nodes.keys().copied().collect();
    for start in starts {
        let mut path = Vec::new();
        let mut positions = HashMap::new();
        let mut current = Some(start);
        while let Some(id) = current.filter(|id| nodes.contains_key(id) && !done.contains(id)) {
            if let Some(&begin) = positions.get(&id) {
                let Some(cycle) = path.get(begin..) else {
                    break;
                };
                let root = cycle
                    .iter()
                    .min_by_key(|id| (nodes[id].skeleton.start_time, **id))
                    .copied();
                for member in cycle {
                    if let Some(node) = nodes.get_mut(member) {
                        node.skeleton.cycle = true;
                    }
                }
                if let Some(node) = root.and_then(|id| nodes.get_mut(&id)) {
                    node.parent = None;
                }
                break;
            }
            positions.insert(id, path.len());
            path.push(id);
            current = nodes.get(&id).and_then(|node| node.parent);
        }
        done.extend(path);
    }
}

/// Orders the nodes depth first and fills depth and `dotted_order`.
fn flatten(mut nodes: HashMap<RunId, Node>) -> Vec<RunSkeleton> {
    break_cycles(&mut nodes);
    let sort_key = |nodes: &HashMap<RunId, Node>, id: &RunId| (nodes[id].skeleton.start_time, *id);
    let mut children: HashMap<RunId, Vec<RunId>> = HashMap::new();
    let mut roots: Vec<RunId> = Vec::new();
    for (id, node) in &nodes {
        match node
            .parent
            .filter(|parent| nodes.contains_key(parent) && parent != id)
        {
            Some(parent) => children.entry(parent).or_default().push(*id),
            None => roots.push(*id),
        }
    }
    for list in children.values_mut() {
        list.sort_by_key(|id| sort_key(&nodes, id));
    }
    roots.sort_by_key(|id| sort_key(&nodes, id));

    let mut placed: Vec<(RunId, u32)> = Vec::with_capacity(nodes.len());
    walk(
        &roots,
        &children,
        &mut HashSet::with_capacity(nodes.len()),
        |id, depth| {
            placed.push((id, depth));
        },
    );

    // Derived dotted orders: the parent's (as placed) plus the run's own
    // segment, within the byte budget.
    let derived_bytes: usize = placed
        .iter()
        .filter(|(id, _)| nodes.get(id).is_some_and(|node| node.stored.is_none()))
        .map(|(_, depth)| (*depth as usize + 1) * (SEGMENT_LEN + 1))
        .sum();
    let full_paths = derived_bytes <= MAX_DERIVED_DOTTED_ORDER_BYTES;
    let mut paths: HashMap<RunId, String> = HashMap::with_capacity(placed.len());
    let mut parents_in_tree: HashMap<RunId, Option<RunId>> = HashMap::with_capacity(placed.len());
    {
        // Recover each placed node's parent within the walk.
        let mut ancestors: Vec<(RunId, u32)> = Vec::new();
        for (id, depth) in &placed {
            while ancestors.last().is_some_and(|(_, d)| *d >= *depth) {
                ancestors.pop();
            }
            parents_in_tree.insert(*id, ancestors.last().map(|(a, _)| *a));
            ancestors.push((*id, *depth));
        }
    }
    let mut runs = Vec::with_capacity(placed.len());
    for (id, depth) in placed {
        let Some(mut node) = nodes.remove(&id) else {
            continue;
        };
        let own = segment_text(node.skeleton.start_time, id);
        let path = match node.stored.take() {
            Some(stored) => stored,
            None if full_paths => match parents_in_tree.get(&id).copied().flatten() {
                Some(parent) => match paths.get(&parent) {
                    Some(prefix) => format!("{prefix}.{own}"),
                    None => own,
                },
                None => own,
            },
            None => own,
        };
        if full_paths {
            paths.insert(id, path.clone());
        }
        node.skeleton.dotted_order = path;
        node.skeleton.depth = depth;
        node.skeleton.rendered_parent_run_id = parents_in_tree.get(&id).copied().flatten();
        runs.push(node.skeleton);
    }
    runs
}

/// Depth-first pre-order from `roots` (iterative, so deep chains cannot
/// overflow the stack), skipping visited nodes.
fn walk(
    roots: &[RunId],
    children: &HashMap<RunId, Vec<RunId>>,
    visited: &mut HashSet<RunId>,
    mut visit: impl FnMut(RunId, u32),
) {
    let mut stack: Vec<(RunId, u32)> = roots.iter().rev().map(|id| (*id, 0)).collect();
    while let Some((id, depth)) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        visit(id, depth);
        if let Some(list) = children.get(&id) {
            stack.extend(
                list.iter()
                    .rev()
                    .map(|child| (*child, depth.saturating_add(1))),
            );
        }
    }
}

struct Totals {
    tokens: Option<u64>,
    cost: Option<Usd>,
    start_time: Option<Timestamp>,
    end_time: Option<Timestamp>,
}

impl Totals {
    fn of(rows: &[SkeletonRow]) -> Self {
        let mut totals = Self {
            tokens: None,
            cost: None,
            start_time: None,
            end_time: None,
        };
        for row in rows {
            totals.start_time = Some(
                totals
                    .start_time
                    .map_or(row.start_time, |t| t.min(row.start_time)),
            );
            totals.end_time = totals.end_time.max(row.end_time);
            let model_run = row
                .run_type
                .as_ref()
                .is_some_and(|t| counts_toward_totals(t.as_str()));
            if model_run {
                if let Some(tokens) = row.total_tokens {
                    totals.tokens = Some(totals.tokens.unwrap_or(0).saturating_add(tokens));
                }
                if let Some(cost) = row.total_cost {
                    totals.cost = Some(totals.cost.unwrap_or(Usd::ZERO).saturating_add(cost));
                }
            }
        }
        totals
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn id(n: u128) -> RunId {
        RunId::from_uuid(Uuid::from_u128(n))
    }

    fn row(n: u128, parent: Option<u128>, start: i64) -> SkeletonRow {
        SkeletonRow {
            id: id(n),
            parent_run_id: parent.map(id),
            project_id: ProjectId::from_uuid(Uuid::from_u128(99)),
            name: Some(format!("run-{n}")),
            run_type: Some(RunType::chain()),
            status: RunStatus::Success,
            start_time: Timestamp::from_micros(1_793_000_000_000_000 + start),
            end_time: None,
            latency_ms: None,
            dotted_order: None,
            total_tokens: None,
            total_cost: None,
            model: None,
            has_start: true,
            last_received_at: Timestamp::from_micros(0),
            identity_conflict: false,
        }
    }

    fn trace() -> TraceId {
        TraceId::from_uuid(Uuid::from_u128(1))
    }

    fn ids(tree: &TraceTree) -> Vec<(u128, u32, bool)> {
        tree.runs
            .iter()
            .map(|r| (r.id.as_uuid().as_u128(), r.depth, r.placeholder))
            .collect()
    }

    fn with_dotted(mut rows: Vec<SkeletonRow>) -> Vec<SkeletonRow> {
        // The dotted orders LangSmith would send for this tree.
        let by_id: HashMap<RunId, SkeletonRow> = rows.iter().map(|r| (r.id, r.clone())).collect();
        for row in &mut rows {
            let mut chain = vec![row.clone()];
            while let Some(parent) = chain.last().and_then(|r| r.parent_run_id) {
                chain.push(by_id[&parent].clone());
            }
            chain.reverse();
            let mut order = DottedOrder::root(chain[0].start_time, chain[0].id);
            for r in &chain[1..] {
                order = order.child(r.start_time, r.id);
            }
            row.dotted_order = Some(order.to_text());
        }
        rows
    }

    #[test]
    fn orders_depth_first_with_siblings_by_start_time() {
        let rows = vec![
            row(4, Some(2), 30),
            row(1, None, 0),
            row(3, Some(1), 20),
            row(2, Some(1), 10),
        ];
        let tree = build_trace_tree(trace(), rows.clone(), 4);
        assert_eq!(
            ids(&tree),
            [(1, 0, false), (2, 1, false), (4, 2, false), (3, 1, false)]
        );
        // Derived dotted orders equal the ones LangSmith would send, and
        // sort in tree order.
        let langsmith = build_trace_tree(trace(), with_dotted(rows), 4);
        assert_eq!(ids(&langsmith), ids(&tree));
        for (derived, stored) in tree.runs.iter().zip(&langsmith.runs) {
            assert_eq!(derived.dotted_order, stored.dotted_order);
        }
        let mut sorted: Vec<&str> = tree.runs.iter().map(|r| r.dotted_order.as_str()).collect();
        sorted.sort_unstable();
        assert_eq!(
            sorted,
            tree.runs
                .iter()
                .map(|r| r.dotted_order.as_str())
                .collect::<Vec<_>>()
        );
        assert_eq!(tree.run_count, 4);
    }

    #[test]
    fn missing_parents_become_placeholders() {
        // An OTLP child whose parent span never arrived.
        let tree = build_trace_tree(trace(), vec![row(5, Some(7), 50), row(6, Some(5), 60)], 2);
        assert_eq!(ids(&tree), [(7, 0, true), (5, 1, false), (6, 2, false)]);
        let placeholder = &tree.runs[0];
        assert_eq!(placeholder.start_time, tree.runs[1].start_time);
        assert_eq!(placeholder.status, RunStatus::Pending);
        assert_eq!(placeholder.name, None);
        assert!(
            tree.runs[2]
                .dotted_order
                .starts_with(&placeholder.dotted_order)
        );
        assert_eq!(tree.run_count, 2);

        // A LangSmith grandchild whose ancestors are missing: placeholders
        // for every ancestor its dotted_order names, so depth = segments - 1.
        let full = with_dotted(vec![
            row(1, None, 0),
            row(2, Some(1), 10),
            row(3, Some(2), 20),
        ]);
        let tree = build_trace_tree(trace(), vec![full[2].clone()], 1);
        assert_eq!(ids(&tree), [(1, 0, true), (2, 1, true), (3, 2, false)]);
        assert_eq!(tree.runs[0].start_time, full[0].start_time);
        assert_eq!(
            tree.runs[2].dotted_order,
            full[2].dotted_order.clone().unwrap()
        );
    }

    #[test]
    fn parent_cycles_do_not_hang_or_lose_runs() {
        let tree = build_trace_tree(
            trace(),
            vec![row(1, Some(2), 5), row(2, Some(1), 0), row(3, Some(3), 9)],
            3,
        );
        assert_eq!(tree.runs.len(), 3);
        assert_eq!(ids(&tree), [(2, 0, false), (1, 1, false), (3, 0, false)]);
    }

    #[test]
    fn cycle_repair_keeps_early_tails_under_the_smallest_cycle_member() {
        let rows = vec![
            row(1, Some(2), 20),
            row(2, Some(1), 10),
            row(3, Some(1), 0),
            row(4, Some(4), 30),
        ];
        for mut order in [rows.clone(), rows.into_iter().rev().collect()] {
            for _ in 0..order.len() {
                let tree = build_trace_tree(trace(), order.clone(), 4);
                assert_eq!(
                    ids(&tree),
                    [(2, 0, false), (1, 1, false), (3, 2, false), (4, 0, false)]
                );
                assert_eq!(
                    tree.runs.iter().map(|r| r.cycle).collect::<Vec<_>>(),
                    [true, true, false, true]
                );
                assert_eq!(tree.runs[0].parent_run_id, Some(id(1)));
                assert_eq!(tree.runs[0].rendered_parent_run_id, None);
                assert_eq!(tree.runs[2].rendered_parent_run_id, Some(id(1)));
                assert_eq!(tree.runs[3].parent_run_id, Some(id(4)));
                assert_eq!(tree.runs[3].rendered_parent_run_id, None);
                order.rotate_left(1);
            }
        }
    }

    #[test]
    fn identity_selection_precedes_totals_and_is_independent_of_row_order() {
        let mut winner = row(2, Some(1), 20);
        winner.run_type = Some(RunType::from("llm"));
        winner.total_tokens = Some(3);
        let mut tied = winner.clone();
        tied.project_id = ProjectId::from_uuid(Uuid::from_u128(100));
        tied.start_time = tied.start_time.saturating_add_micros(-10);
        tied.total_tokens = Some(50);
        let mut late = winner.clone();
        late.project_id = ProjectId::from_uuid(Uuid::from_u128(101));
        late.has_start = false;
        late.last_received_at = Timestamp::from_micros(100);
        late.total_tokens = Some(90);
        let rows = vec![late, tied, row(1, None, 0), winner];
        let expected = build_trace_tree(trace(), rows.clone(), 2);
        assert_eq!(expected.total_tokens, Some(3));
        assert_eq!(expected.runs[0].total_tokens, Some(3));
        assert!(expected.runs[1].identity_conflict);
        assert_eq!(
            expected.runs[1].project_id,
            ProjectId::from_uuid(Uuid::from_u128(99))
        );
        for mut order in [rows.clone(), rows.into_iter().rev().collect()] {
            for _ in 0..order.len() {
                assert_eq!(build_trace_tree(trace(), order.clone(), 2), expected);
                order.rotate_left(1);
            }
        }
    }

    #[test]
    fn totals_count_model_runs_only() {
        let mut chain = row(1, None, 0);
        chain.total_tokens = Some(100);
        chain.end_time = Some(Timestamp::from_micros(1_793_000_000_000_900));
        let mut llm = row(2, Some(1), 10);
        llm.run_type = Some(RunType::new("llm"));
        llm.total_tokens = Some(100);
        llm.total_cost = Usd::from_dollars(0.5);
        let mut embedding = row(3, Some(1), 20);
        embedding.run_type = Some(RunType::new("embedding"));
        embedding.total_tokens = Some(5);
        let tree = build_trace_tree(trace(), vec![chain, llm, embedding], 10);
        assert_eq!(tree.total_tokens, Some(105));
        assert_eq!(tree.total_cost, Usd::from_dollars(0.5));
        assert_eq!(
            tree.start_time,
            Some(Timestamp::from_micros(1_793_000_000_000_000))
        );
        assert_eq!(
            tree.end_time,
            Some(Timestamp::from_micros(1_793_000_000_000_900))
        );
        assert_eq!(tree.run_count, 10);

        let empty = build_trace_tree(trace(), Vec::new(), 0);
        assert!(empty.runs.is_empty());
        assert_eq!(empty.total_tokens, None);
        assert_eq!(empty.start_time, None);
    }

    #[test]
    fn deep_chains_stay_within_the_byte_budget() {
        // 2,000 levels would need ~118 MB of full paths.
        let rows: Vec<SkeletonRow> = (1..=2_000_u128)
            .map(|n| row(n, (n > 1).then(|| n - 1), i64::try_from(n).unwrap()))
            .collect();
        let tree = build_trace_tree(trace(), rows, 2_000);
        assert_eq!(tree.runs.len(), 2_000);
        assert_eq!(tree.runs[1_999].depth, 1_999);
        assert_eq!(tree.runs[1_999].dotted_order.len(), SEGMENT_LEN);
        let shallow = build_trace_tree(trace(), vec![row(1, None, 0), row(2, Some(1), 1)], 2);
        assert_eq!(shallow.runs[1].dotted_order.len(), 2 * SEGMENT_LEN + 1);
    }

    #[test]
    fn duplicate_rows_and_bad_stored_orders_are_tolerated() {
        let mut bad = row(2, Some(1), 10);
        bad.dotted_order = Some("garbage".to_owned());
        let tree = build_trace_tree(trace(), vec![row(1, None, 0), bad, row(1, None, 0)], 3);
        assert_eq!(ids(&tree), [(1, 0, false), (2, 1, false)]);
        assert!(tree.runs[1].dotted_order.contains('.'));
    }

    #[test]
    fn a_conflict_storage_flagged_survives_either_row_order() {
        // Both rows are the same identity, so only the flag says there was a
        // conflict: storage selected a winner before these rows got here.
        let mut flagged = row(1, None, 0);
        flagged.identity_conflict = true;
        for rows in [
            vec![flagged.clone(), row(1, None, 0)],
            vec![row(1, None, 0), flagged.clone()],
        ] {
            let tree = build_trace_tree(trace(), rows, 1);
            assert_eq!(ids(&tree), [(1, 0, false)]);
            assert!(tree.runs[0].identity_conflict);
        }
    }

    #[test]
    fn skeletons_show_the_cost_of_their_subtree() {
        let mut llm = row(2, Some(1), 10);
        llm.run_type = Some(RunType::new("llm"));
        llm.total_tokens = Some(7);
        llm.total_cost = Usd::from_dollars(0.5);
        let tree = build_trace_tree(trace(), vec![row(1, None, 0), llm], 2);
        assert_eq!(ids(&tree), [(1, 0, false), (2, 1, false)]);
        for run in &tree.runs {
            assert_eq!(run.total_tokens, Some(7));
            assert_eq!(run.total_cost, Usd::from_dollars(0.5));
        }
    }

    #[test]
    fn a_missing_parent_takes_its_earliest_child_and_smallest_project() {
        let project = |n| ProjectId::from_uuid(Uuid::from_u128(n));
        let mut late = row(5, Some(7), 50);
        late.project_id = project(100);
        let mut tied_high = row(6, Some(7), 20);
        tied_high.project_id = project(300);
        let mut tied_low = row(8, Some(7), 20);
        tied_low.project_id = project(200);
        let expected = tied_low.start_time;
        // Rows reach the placeholder in hash order, which differs per build.
        for _ in 0..64 {
            let rows = vec![late.clone(), tied_high.clone(), tied_low.clone()];
            let tree = build_trace_tree(trace(), rows, 3);
            assert_eq!(
                ids(&tree),
                [(7, 0, true), (6, 1, false), (8, 1, false), (5, 1, false)]
            );
            assert_eq!(tree.runs[0].start_time, expected);
            assert_eq!(tree.runs[0].project_id, project(200));
        }
    }

    fn chain(levels: u128) -> Vec<SkeletonRow> {
        (1..=levels)
            .map(|n| row(n, (n > 1).then(|| n - 1), i64::try_from(n).unwrap()))
            .collect()
    }

    #[test]
    fn derived_paths_stop_exactly_at_the_byte_budget() {
        let need = |levels: usize| (1..=levels).map(|l| l * (SEGMENT_LEN + 1)).sum::<usize>();
        assert!(need(1_066) <= MAX_DERIVED_DOTTED_ORDER_BYTES);
        assert!(need(1_067) > MAX_DERIVED_DOTTED_ORDER_BYTES);

        let fits = build_trace_tree(trace(), chain(1_066), 1_066);
        assert_eq!(
            fits.runs[1_065].dotted_order.len(),
            1_066 * (SEGMENT_LEN + 1) - 1
        );
        let over = build_trace_tree(trace(), chain(1_067), 1_067);
        assert_eq!(over.runs[1_066].dotted_order.len(), SEGMENT_LEN);
        assert_eq!(over.runs[1_066].depth, 1_066);
    }

    #[test]
    fn cycle_discovery_stays_linear_on_a_long_chain() {
        // ADR 0025 bounds it by nodes and edges; 50,000 is the most runs a
        // trace returns (LIM-033). Revisiting finished nodes builds the same
        // tree, so only the time can show it: the linear walk takes about a
        // second under load, and a quadratic one does not finish in the limit.
        const LEVELS: u128 = 50_000;
        let (finished, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let tree = build_trace_tree(trace(), chain(LEVELS), 50_000);
            finished.send(tree.runs.len()).unwrap();
        });
        assert_eq!(
            result.recv_timeout(std::time::Duration::from_secs(60)),
            Ok(50_000)
        );
    }

    #[test]
    fn stored_orders_that_disagree_render_one_placeholder_on_every_read() {
        // ADR 0025: runs of one trace come from several processes and projects
        // and can name a parent that never arrives, and the forest stays the
        // same from read to read. Rows arrive in hash order, which differs per
        // build. (id, project, ancestors as (id, start)).
        let stored = |n: u128, project: u128, ancestors: [(u128, i64); 2]| {
            let at = |start| row(0, None, start).start_time;
            let [(root, root_start), (middle, middle_start)] = ancestors;
            let mut child = row(n, None, 100);
            child.project_id = ProjectId::from_uuid(Uuid::from_u128(project));
            let order = DottedOrder::root(at(root_start), id(root))
                .child(at(middle_start), id(middle))
                .child(child.start_time, child.id);
            child.dotted_order = Some(order.to_text());
            child
        };
        let rows = vec![
            stored(10, 300, [(1, 0), (3, 10)]),
            stored(11, 200, [(2, 0), (3, 10)]),
            stored(12, 200, [(1, 0), (3, 10)]),
            stored(13, 100, [(1, 0), (3, 20)]),
        ];
        let first = build_trace_tree(trace(), rows.clone(), 4);
        assert_eq!(
            ids(&first),
            [
                (1, 0, true),
                (3, 1, true),
                (10, 2, false),
                (11, 2, false),
                (12, 2, false),
                (13, 2, false),
                (2, 0, true),
            ]
        );
        // The earliest start, then the smallest project, then the smallest parent.
        assert_eq!(first.runs[1].start_time, row(0, None, 10).start_time);
        assert_eq!(
            first.runs[1].project_id,
            ProjectId::from_uuid(Uuid::from_u128(200))
        );
        assert_eq!(first.runs[1].parent_run_id, Some(id(1)));
        for _ in 0..64 {
            assert_eq!(build_trace_tree(trace(), rows.clone(), 4), first);
        }

        // A stored order never rewrites a run that did arrive.
        let arrived = row(3, None, 50);
        let mut rows = rows;
        rows.push(arrived.clone());
        for _ in 0..64 {
            let tree = build_trace_tree(trace(), rows.clone(), 5);
            let run = tree.runs.iter().find(|run| run.id == id(3)).unwrap();
            assert!(!run.placeholder);
            assert_eq!(run.start_time, arrived.start_time);
            assert_eq!(run.project_id, arrived.project_id);
        }
    }
}
