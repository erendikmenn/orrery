//! The synthetic workload of the storage and query benchmarks
//! (`docs/benchmarks.md`): deterministic LangSmith-style traces of a
//! `chain` root with an `llm`, a `tool` and another `llm` child, every run
//! sending a start and an end event (8 events per trace), with dotted
//! orders, tags, user metadata, a thread id on every fourth trace, model,
//! tokens and cost on the `llm` runs, JSON inputs and outputs of 20 to 40
//! words, 1 % failed roots and 1 % of root inputs containing "refund",
//! started uniformly over the 7 days before `now`. A share of the traces
//! can lose their root runs: the shape of live and killed agents
//! (`docs/contracts/data-model.md` section 5.7).

// One function builds one trace, top to bottom.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::too_many_lines
)]

use orrery_core::dotted_order::DottedOrder;
use orrery_core::ids::{EventId, ProjectId, RequestId, RunId, TraceId, WorkspaceScope};
use orrery_core::run::{
    EventKind, EventSource, Payload, RunEvent, RunFields, RunIdentity, RunType, event_time,
};
use orrery_core::time::Timestamp;
use orrery_core::usage::{CostUsage, TokenUsage, Usd};

/// Events per trace (4 runs, a start and an end each).
pub const EVENTS_PER_TRACE: u64 = 8;
const DAY_MICROS: i64 = 86_400_000_000;

const WORDS: &[&str] = &[
    "agent",
    "invoice",
    "shipping",
    "delay",
    "customer",
    "order",
    "status",
    "search",
    "weather",
    "summary",
    "translate",
    "python",
    "error",
    "retry",
    "database",
    "schema",
    "deploy",
    "account",
    "password",
    "billing",
    "subscription",
    "upgrade",
    "cancel",
    "report",
    "analysis",
    "chart",
    "email",
    "draft",
    "meeting",
    "calendar",
    "travel",
    "flight",
    "hotel",
    "recipe",
    "workout",
    "contract",
    "review",
    "policy",
    "privacy",
    "security",
    "latency",
    "throughput",
    "cluster",
];

/// xorshift64*, so every run generates the same data.
pub struct Rng(pub u64);

impl Rng {
    /// The next number.
    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// A number below `n`.
    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    /// `n` words of the vocabulary.
    pub fn words(&mut self, n: usize) -> String {
        (0..n)
            .map(|_| WORDS[self.below(WORDS.len() as u64) as usize])
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The benchmark's synthetic workload: traces of a chain root with an
/// llm, a tool and another llm child; every run sends a start and an end
/// (8 events per trace), spread over the last 7 days.
pub struct Workload {
    /// The workspace of every run.
    pub scope: WorkspaceScope,
    /// The project of every run.
    pub project: ProjectId,
    /// The end of the 7 days the traces start in, and their receive time.
    pub now: Timestamp,
    /// The percentage of traces delivered without their root run.
    pub rootless_percent: u64,
}

impl Workload {
    /// Trace `index` of the workload and its events.
    pub fn trace(&self, rng: &mut Rng, index: u64) -> (TraceId, Vec<RunEvent>) {
        let start = self
            .now
            .saturating_add_micros(-(rng.below(7 * DAY_MICROS as u64) as i64));
        let root_id = RunId::new_v7();
        let trace = TraceId::from_uuid(root_id.as_uuid());
        let root_order = DottedOrder::root(start, root_id);
        let thread = index
            .is_multiple_of(4)
            .then(|| format!("thread-{}", rng.below(2_000)));
        let user = format!("user-{}", rng.below(500));
        let mut question = rng.words(30);
        if rng.below(100) == 0 {
            question.push_str(" refund");
        }
        let mut events = Vec::with_capacity(EVENTS_PER_TRACE as usize);
        let request = RequestId::new_v7();
        let mut op = 0_u32;
        let mut push = |identity: RunIdentity, kind: EventKind, fields: RunFields| {
            let received = self.now;
            events.push(RunEvent {
                event_time: event_time(kind, identity.start_time, fields.end_time, None, received),
                identity,
                event_id: EventId::derive(request, op),
                seq: u64::from(op),
                kind,
                received_at: received,
                source: EventSource::Langsmith,
                request_id: request,
                fields,
            });
            op += 1;
        };
        let identity = |run: RunId, start: Timestamp| RunIdentity {
            workspace_id: self.scope.workspace_id(),
            project_id: self.project,
            trace_id: trace,
            run_id: run,
            start_time: start,
        };
        let metadata = Some(
            [("user".to_owned(), user)]
                .into_iter()
                .chain(thread.clone().map(|t| ("thread_id".to_owned(), t)))
                .collect(),
        );

        let mut cursor = start;
        let mut child_ends = start;
        for (position, run_type) in ["llm", "tool", "llm"].iter().enumerate() {
            let child_start = cursor.saturating_add_micros(1_000);
            let latency = 50_000 + rng.below(2_000_000) as i64;
            let child_end = child_start.saturating_add_micros(latency);
            cursor = child_end;
            child_ends = child_end;
            let child = RunId::new_v7();
            let order = root_order.child(child_start, child);
            let base = RunFields {
                name: Some(format!("{run_type}-{position}")),
                run_type: Some(RunType::new(*run_type)),
                parent_run_id: Some(root_id),
                dotted_order: Some(order.to_text()),
                thread_id: thread.clone(),
                model: (*run_type == "llm").then(|| "claude-haiku".to_owned()),
                metadata: metadata.clone(),
                tags: Some(vec!["bench".to_owned()]),
                ..RunFields::default()
            };
            push(
                identity(child, child_start),
                EventKind::Start,
                RunFields {
                    inputs: Some(Payload::inline(format!(
                        "{{\"messages\":[{{\"role\":\"user\",\"content\":\"{}\"}}]}}",
                        rng.words(20)
                    ))),
                    ..base.clone()
                },
            );
            let tokens = 50 + rng.below(1_000);
            push(
                identity(child, child_start),
                EventKind::End,
                RunFields {
                    end_time: Some(child_end),
                    outputs: Some(Payload::inline(format!(
                        "{{\"content\":\"{}\"}}",
                        rng.words(25)
                    ))),
                    tokens: TokenUsage {
                        prompt_tokens: (*run_type == "llm").then_some(tokens * 3 / 4),
                        completion_tokens: (*run_type == "llm").then_some(tokens / 4),
                        total_tokens: (*run_type == "llm").then_some(tokens),
                    },
                    cost: CostUsage {
                        total_cost: (*run_type == "llm")
                            .then(|| Usd::from_nanos(tokens as i64 * 1_000)),
                        ..CostUsage::default()
                    },
                    ..base
                },
            );
        }
        let root_fields = RunFields {
            name: Some("agent".to_owned()),
            run_type: Some(RunType::chain()),
            dotted_order: Some(root_order.to_text()),
            thread_id: thread,
            metadata,
            tags: Some(vec!["bench".to_owned(), "prod".to_owned()]),
            ..RunFields::default()
        };
        push(
            identity(root_id, start),
            EventKind::Start,
            RunFields {
                inputs: Some(Payload::inline(format!("{{\"question\":\"{question}\"}}"))),
                ..root_fields.clone()
            },
        );
        let failed = rng.below(100) == 0;
        push(
            identity(root_id, start),
            EventKind::End,
            RunFields {
                end_time: Some(child_ends.saturating_add_micros(500)),
                outputs: Some(Payload::inline(format!(
                    "{{\"answer\":\"{}\"}}",
                    rng.words(40)
                ))),
                error: failed.then(|| Payload::inline("\"tool timeout exceeded\"")),
                ..root_fields
            },
        );
        if index % 100 < self.rootless_percent {
            events.retain(|event| event.identity.run_id != root_id);
        }
        (trace, events)
    }
}
