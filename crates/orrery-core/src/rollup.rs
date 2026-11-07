//! Token and cost rollups (`docs/contracts/langsmith-compat.md` section
//! 9.1, `docs/contracts/data-model.md` section 9).
//!
//! LangSmith shows a parent run with the usage of its descendants: the
//! trace tree displays "the total usage for the entire trace, aggregated
//! values for each parent run" and each model run's own usage. orrery's
//! run reads do the same: a run's `prompt_tokens`, `completion_tokens`,
//! `total_tokens`, `prompt_cost`, `completion_cost` and `total_cost` are
//! sums over the model runs (`llm`, `embedding`) of its subtree, itself
//! included; a root run's are the totals of its whole trace. Counting
//! only model runs keeps the no-double-counting rule of trace and project
//! totals: a chain that repeats its child's usage adds nothing. A run's
//! own reported usage stays in its `usage_details`.
//!
//! This is the reference implementation; the trace store computes the
//! same in its queries and is tested against it.

use std::collections::{HashMap, HashSet};

use crate::dotted_order::DottedOrder;
use crate::ids::RunId;
use crate::usage::{CostUsage, TokenUsage, Usd, counts_toward_totals};

/// How many levels of stored parents a run without `dotted_order` is
/// credited to: the trace store's recursive query stops there (ClickHouse
/// refuses recursions deeper than 1,000), and so does this reference.
pub const MAX_PARENT_CHAIN: usize = 512;

/// What a rollup needs of one stored run.
#[derive(Clone, Debug, PartialEq)]
pub struct UsageNode {
    /// The run.
    pub run_id: RunId,
    /// Its parent, if any.
    pub parent_run_id: Option<RunId>,
    /// Its stored `dotted_order` (LangSmith runs), which names every
    /// ancestor even when some are not stored.
    pub dotted_order: Option<String>,
    /// Its run type.
    pub run_type: Option<String>,
    /// Its own token counts.
    pub tokens: TokenUsage,
    /// Its own costs.
    pub cost: CostUsage,
}

/// Rolled-up usage: each field the sum over the contributing model runs
/// that have it, `None` when none has it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rollup {
    /// Token counts.
    pub tokens: TokenUsage,
    /// Costs.
    pub cost: CostUsage,
}

impl Rollup {
    /// Adds a model run's own usage.
    fn add(&mut self, tokens: &TokenUsage, cost: &CostUsage) {
        fn count(sum: &mut Option<u64>, value: Option<u64>) {
            if let Some(value) = value {
                *sum = Some(sum.unwrap_or(0).saturating_add(value));
            }
        }
        fn amount(sum: &mut Option<Usd>, value: Option<Usd>) {
            if let Some(value) = value {
                *sum = Some(sum.unwrap_or(Usd::ZERO).saturating_add(value));
            }
        }
        count(&mut self.tokens.prompt_tokens, tokens.prompt_tokens);
        count(&mut self.tokens.completion_tokens, tokens.completion_tokens);
        count(&mut self.tokens.total_tokens, tokens.total_tokens);
        amount(&mut self.cost.prompt_cost, cost.prompt_cost);
        amount(&mut self.cost.completion_cost, cost.completion_cost);
        amount(&mut self.cost.total_cost, cost.total_cost);
    }

    /// Whether nothing contributed.
    pub const fn is_empty(&self) -> bool {
        self.tokens.is_empty() && self.cost.is_empty()
    }
}

/// The ancestors of `node` among the runs of its trace: every run its
/// stored `dotted_order` names (stored or not), else the chain of stored
/// parents (stopping at a missing one, a cycle, or [`MAX_PARENT_CHAIN`]
/// levels).
fn ancestors(node: &UsageNode, by_id: &HashMap<RunId, &UsageNode>) -> Vec<RunId> {
    if let Some(order) = node
        .dotted_order
        .as_deref()
        .and_then(|t| DottedOrder::parse(t).ok())
        && order.run_id() == node.run_id
    {
        return order.ancestors().iter().map(|s| s.run_id).collect();
    }
    let mut chain = Vec::new();
    let mut seen = HashSet::from([node.run_id]);
    let mut current = node.parent_run_id;
    while let Some(parent) = current {
        if chain.len() >= MAX_PARENT_CHAIN || !seen.insert(parent) {
            break;
        }
        chain.push(parent);
        current = by_id.get(&parent).and_then(|p| p.parent_run_id);
    }
    chain
}

/// The rollup of every run of one trace: for a root (a run without
/// parent), the sum over every model run of the trace; for any other run,
/// over the model runs of its subtree, itself included. `nodes` are the
/// trace's stored runs; a run named twice is taken once.
pub fn rollups(nodes: &[UsageNode]) -> HashMap<RunId, Rollup> {
    let by_id: HashMap<RunId, &UsageNode> = nodes.iter().map(|n| (n.run_id, n)).collect();
    let mut rolled: HashMap<RunId, Rollup> =
        by_id.keys().map(|id| (*id, Rollup::default())).collect();
    let mut trace_total = Rollup::default();
    for node in by_id.values() {
        let counts = node.run_type.as_deref().is_some_and(counts_toward_totals);
        if !counts || (node.tokens.is_empty() && node.cost.is_empty()) {
            continue;
        }
        trace_total.add(&node.tokens, &node.cost);
        let mut targets = ancestors(node, &by_id);
        targets.push(node.run_id);
        for target in targets {
            if let Some(rollup) = rolled.get_mut(&target) {
                rollup.add(&node.tokens, &node.cost);
            }
        }
    }
    for node in by_id.values() {
        if node.parent_run_id.is_none()
            && let Some(rollup) = rolled.get_mut(&node.run_id)
        {
            *rollup = trace_total;
        }
    }
    rolled
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dotted_order::segment_text;
    use crate::time::Timestamp;

    fn tokens(total: u64) -> TokenUsage {
        TokenUsage {
            prompt_tokens: Some(total - 1),
            completion_tokens: Some(1),
            total_tokens: Some(total),
        }
    }

    fn node(id: RunId, parent: Option<RunId>, run_type: &str, total: Option<u64>) -> UsageNode {
        UsageNode {
            run_id: id,
            parent_run_id: parent,
            dotted_order: None,
            run_type: Some(run_type.to_owned()),
            tokens: total.map(tokens).unwrap_or_default(),
            cost: CostUsage {
                total_cost: total.map(|t| Usd::from_nanos(i64::try_from(t).unwrap() * 1_000)),
                ..CostUsage::default()
            },
        }
    }

    #[test]
    fn parents_sum_their_subtree_and_roots_their_trace() {
        let (root, agent, llm1, tool, llm2, chain_with_usage) = (
            RunId::new_v7(),
            RunId::new_v7(),
            RunId::new_v7(),
            RunId::new_v7(),
            RunId::new_v7(),
            RunId::new_v7(),
        );
        // A chain that repeats its child's usage adds nothing.
        let nodes = vec![
            node(root, None, "chain", None),
            node(agent, Some(root), "chain", None),
            node(llm1, Some(agent), "llm", Some(10)),
            node(tool, Some(agent), "tool", None),
            node(llm2, Some(tool), "embedding", Some(5)),
            node(chain_with_usage, Some(root), "chain", Some(10)),
        ];
        let rolled = rollups(&nodes);
        assert_eq!(rolled[&root].tokens.total_tokens, Some(15));
        assert_eq!(rolled[&root].cost.total_cost, Some(Usd::from_nanos(15_000)));
        assert_eq!(rolled[&agent].tokens.total_tokens, Some(15));
        assert_eq!(rolled[&agent].tokens.prompt_tokens, Some(13));
        assert_eq!(rolled[&tool].tokens.total_tokens, Some(5));
        assert_eq!(rolled[&llm1].tokens.total_tokens, Some(10));
        // Unknown is not 0: no model run below.
        assert_eq!(rolled[&chain_with_usage], Rollup::default());
        assert!(rolled[&chain_with_usage].is_empty());
        assert_eq!(rolled[&llm1].cost.prompt_cost, None);
    }

    #[test]
    fn dotted_orders_reach_ancestors_that_are_not_stored() {
        let (root, missing, llm) = (RunId::new_v7(), RunId::new_v7(), RunId::new_v7());
        let t = Timestamp::from_micros(1_793_000_000_000_000);
        let order = format!(
            "{}.{}.{}",
            segment_text(t, root),
            segment_text(t, missing),
            segment_text(t, llm)
        );
        let mut leaf = node(llm, Some(missing), "llm", Some(7));
        leaf.dotted_order = Some(order);
        let rolled = rollups(&[node(root, None, "chain", None), leaf]);
        assert_eq!(rolled[&root].tokens.total_tokens, Some(7));
        assert!(!rolled.contains_key(&missing));
    }

    #[test]
    fn orphans_count_toward_the_trace_and_cycles_end() {
        let (root, orphan_parent, orphan, a, b) = (
            RunId::new_v7(),
            RunId::new_v7(),
            RunId::new_v7(),
            RunId::new_v7(),
            RunId::new_v7(),
        );
        let rolled = rollups(&[
            node(root, None, "chain", None),
            node(orphan, Some(orphan_parent), "llm", Some(3)),
            // A cycle (corrupt or hostile parents) terminates.
            node(a, Some(b), "chain", None),
            node(b, Some(a), "llm", Some(2)),
        ]);
        // The root reports the whole trace, orphans included.
        assert_eq!(rolled[&root].tokens.total_tokens, Some(5));
        assert_eq!(rolled[&orphan].tokens.total_tokens, Some(3));
        assert_eq!(rolled[&a].tokens.total_tokens, Some(2));
        assert_eq!(rolled[&b].tokens.total_tokens, Some(2));
    }

    #[test]
    fn a_rollup_with_tokens_or_a_cost_is_not_empty() {
        assert!(Rollup::default().is_empty());
        let only_tokens = Rollup {
            tokens: tokens(3),
            ..Rollup::default()
        };
        assert!(!only_tokens.is_empty());
        let only_cost = Rollup {
            cost: CostUsage {
                total_cost: Some(Usd::from_nanos(1)),
                ..CostUsage::default()
            },
            ..Rollup::default()
        };
        assert!(!only_cost.is_empty());
    }

    #[test]
    fn a_dotted_order_counts_only_when_it_ends_at_its_run() {
        let (root, named, parent, llm) = (
            RunId::new_v7(),
            RunId::new_v7(),
            RunId::new_v7(),
            RunId::new_v7(),
        );
        let t = Timestamp::from_micros(1_793_000_000_000_000);
        let total = |rolled: &HashMap<RunId, Rollup>, id: RunId| rolled[&id].tokens.total_tokens;
        let read = |order: String| {
            let mut leaf = node(llm, Some(parent), "llm", Some(7));
            leaf.dotted_order = Some(order);
            rollups(&[
                node(root, None, "chain", None),
                node(named, Some(root), "chain", None),
                node(parent, Some(root), "chain", None),
                leaf,
            ])
        };

        // Its own order wins over the stored parent.
        let rolled = read(format!(
            "{}.{}.{}",
            segment_text(t, root),
            segment_text(t, named),
            segment_text(t, llm)
        ));
        assert_eq!(total(&rolled, named), Some(7));
        assert_eq!(total(&rolled, parent), None);

        // An order that ends at another run says nothing about this one.
        let rolled = read(format!(
            "{}.{}",
            segment_text(t, root),
            segment_text(t, named)
        ));
        assert_eq!(total(&rolled, named), None);
        assert_eq!(total(&rolled, parent), Some(7));
    }
}
