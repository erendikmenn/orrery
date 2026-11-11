//! Run types (`docs/contracts/data-model.md` section 4.2).
//!
//! `run_type` is an open string. LangSmith values are stored as sent; for
//! OTLP spans the type is inferred from the instrumentation's attributes.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::usage::counts_toward_totals;

/// The type of a run: `llm`, `chain`, `tool`, `retriever`, `embedding`,
/// `prompt`, `parser`, or any other string.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RunType(String);

impl RunType {
    /// A model call.
    pub const LLM: &'static str = "llm";
    /// A composite step (the default).
    pub const CHAIN: &'static str = "chain";
    /// A tool call.
    pub const TOOL: &'static str = "tool";
    /// A retrieval step.
    pub const RETRIEVER: &'static str = "retriever";
    /// An embedding call.
    pub const EMBEDDING: &'static str = "embedding";
    /// Prompt formatting.
    pub const PROMPT: &'static str = "prompt";
    /// Output parsing.
    pub const PARSER: &'static str = "parser";
    /// A decision-model evaluation (reserved).
    pub const DECISION: &'static str = "decision";

    /// A run type with the given text, as sent.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The `chain` type, which runs default to.
    pub fn chain() -> Self {
        Self::new(Self::CHAIN)
    }

    /// The text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether runs of this type count toward token and cost totals.
    pub fn counts_toward_totals(&self) -> bool {
        counts_toward_totals(&self.0)
    }
}

impl fmt::Display for RunType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for RunType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RunType({:?})", self.0)
    }
}

impl From<&str> for RunType {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

/// The run type inferred for an OTLP span.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferredRunType {
    /// The run type.
    pub run_type: RunType,
    /// The span is an agent (OpenInference `AGENT`): the run is a `chain`
    /// and its metadata gets `ls_agent = "true"`.
    pub is_agent: bool,
}

impl InferredRunType {
    fn plain(run_type: &str) -> Self {
        Self {
            run_type: RunType::new(run_type),
            is_agent: false,
        }
    }
}

/// Infers the run type of an OTLP span from its string attributes
/// (`attribute(name)` returns a non-empty string value or `None`): the type
/// [`classify_otlp_run_type`] names, otherwise `chain`.
pub fn infer_otlp_run_type<'a>(attribute: impl Fn(&str) -> Option<&'a str>) -> InferredRunType {
    classify_otlp_run_type(attribute).unwrap_or_else(|| InferredRunType::plain(RunType::CHAIN))
}

/// The run type the attribute rules of an OTLP span name, or `None` when no
/// rule answers (`attribute(name)` returns a non-empty string value or
/// `None`). The first rule that applies wins:
///
/// 1. `langsmith.span.kind`, as is;
/// 2. `openinference.span.kind` (`AGENT` is a `chain` marked as an agent,
///    other kinds are lowercased);
/// 3. `gen_ai.operation.name` (`invoke_agent` is a `chain` marked as an
///    agent, like OpenInference `AGENT`);
/// 4. `traceloop.span.kind`, then Traceloop's `llm.request.type` (which its
///    model instrumentations set instead of `gen_ai.operation.name`);
/// 5. `langfuse.observation.type`;
/// 6. `ai.operationId` (the Vercel AI SDK's model and tool calls; any other
///    operation it names is a `chain`).
///
/// A span none of them types is left to the caller, which may know its
/// producer (`docs/contracts/data-model.md` section 4.2).
pub fn classify_otlp_run_type<'a>(
    attribute: impl Fn(&str) -> Option<&'a str>,
) -> Option<InferredRunType> {
    let get = |name: &str| attribute(name).filter(|value| !value.is_empty());

    if let Some(kind) = get("langsmith.span.kind") {
        return Some(InferredRunType::plain(kind));
    }
    if let Some(kind) = get("openinference.span.kind") {
        return Some(if kind.eq_ignore_ascii_case("AGENT") {
            InferredRunType {
                run_type: RunType::chain(),
                is_agent: true,
            }
        } else {
            InferredRunType::plain(&kind.to_ascii_lowercase())
        });
    }
    if let Some(operation) = get("gen_ai.operation.name") {
        if operation == "invoke_agent" {
            return Some(InferredRunType {
                run_type: RunType::chain(),
                is_agent: true,
            });
        }
        let run_type = match operation {
            "chat" | "text_completion" | "generate_content" => Some(RunType::LLM),
            "embeddings" => Some(RunType::EMBEDDING),
            "execute_tool" => Some(RunType::TOOL),
            "retrieval" => Some(RunType::RETRIEVER),
            "create_agent" | "invoke_workflow" | "plan" => Some(RunType::CHAIN),
            _ => None,
        };
        if let Some(run_type) = run_type {
            return Some(InferredRunType::plain(run_type));
        }
    }
    if let Some(kind) = get("traceloop.span.kind") {
        let run_type = match kind {
            "workflow" | "task" | "agent" => Some(RunType::CHAIN),
            "tool" => Some(RunType::TOOL),
            _ => None,
        };
        if let Some(run_type) = run_type {
            return Some(InferredRunType::plain(run_type));
        }
    }
    if let Some(request) = get("llm.request.type") {
        let run_type = match request {
            "chat" | "completion" => Some(RunType::LLM),
            "embedding" => Some(RunType::EMBEDDING),
            "rerank" => Some("reranker"),
            _ => None,
        };
        if let Some(run_type) = run_type {
            return Some(InferredRunType::plain(run_type));
        }
    }
    if let Some(kind) = get("langfuse.observation.type") {
        let run_type = match kind {
            "generation" => RunType::LLM,
            "embedding" => RunType::EMBEDDING,
            "tool" => RunType::TOOL,
            "retriever" => RunType::RETRIEVER,
            _ => RunType::CHAIN,
        };
        return Some(InferredRunType::plain(run_type));
    }
    let run_type = match get("ai.operationId")? {
        "ai.generateText.doGenerate"
        | "ai.streamText.doStream"
        | "ai.generateObject.doGenerate"
        | "ai.streamObject.doStream" => RunType::LLM,
        "ai.embed.doEmbed" | "ai.embedMany.doEmbed" => RunType::EMBEDDING,
        "ai.toolCall" => RunType::TOOL,
        _ => RunType::CHAIN,
    };
    Some(InferredRunType::plain(run_type))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn infer(attributes: &[(&str, &str)]) -> InferredRunType {
        let map: HashMap<&str, &str> = attributes.iter().copied().collect();
        infer_otlp_run_type(|name| map.get(name).copied())
    }

    fn infer_type(attributes: &[(&str, &str)]) -> String {
        infer(attributes).run_type.as_str().to_owned()
    }

    #[test]
    fn langsmith_kind_wins_as_is() {
        assert_eq!(
            infer_type(&[
                ("langsmith.span.kind", "Retriever"),
                ("openinference.span.kind", "LLM")
            ]),
            "Retriever"
        );
    }

    #[test]
    fn openinference_kinds_are_lowercased() {
        for (kind, expected) in [
            ("LLM", "llm"),
            ("CHAIN", "chain"),
            ("TOOL", "tool"),
            ("RETRIEVER", "retriever"),
            ("EMBEDDING", "embedding"),
            ("PROMPT", "prompt"),
            ("RERANKER", "reranker"),
            ("GUARDRAIL", "guardrail"),
            ("EVALUATOR", "evaluator"),
            ("DECISION", "decision"),
        ] {
            assert_eq!(
                infer(&[("openinference.span.kind", kind)]),
                InferredRunType::plain(expected)
            );
        }
        assert_eq!(
            infer(&[
                ("openinference.span.kind", "AGENT"),
                ("gen_ai.operation.name", "chat")
            ]),
            InferredRunType {
                run_type: RunType::chain(),
                is_agent: true
            }
        );
    }

    #[test]
    fn gen_ai_operations_map_to_types() {
        for (operation, expected) in [
            ("chat", "llm"),
            ("text_completion", "llm"),
            ("generate_content", "llm"),
            ("embeddings", "embedding"),
            ("execute_tool", "tool"),
            ("retrieval", "retriever"),
            ("create_agent", "chain"),
            ("invoke_workflow", "chain"),
            ("plan", "chain"),
        ] {
            assert_eq!(
                infer(&[("gen_ai.operation.name", operation)]),
                InferredRunType::plain(expected),
                "{operation}"
            );
        }
        // An agent invocation is a chain marked as an agent.
        assert_eq!(
            infer(&[("gen_ai.operation.name", "invoke_agent")]),
            InferredRunType {
                run_type: RunType::chain(),
                is_agent: true
            }
        );
        // An unknown operation falls through to the next rule.
        assert_eq!(
            infer_type(&[
                ("gen_ai.operation.name", "teleport"),
                ("traceloop.span.kind", "tool")
            ]),
            "tool"
        );
    }

    #[test]
    fn traceloop_and_langfuse_kinds_map_to_types() {
        for (kind, expected) in [
            ("workflow", "chain"),
            ("task", "chain"),
            ("agent", "chain"),
            ("tool", "tool"),
        ] {
            assert_eq!(infer_type(&[("traceloop.span.kind", kind)]), expected);
        }
        assert_eq!(
            infer_type(&[
                ("traceloop.span.kind", "unknown"),
                ("langfuse.observation.type", "generation")
            ]),
            "llm"
        );
        // Traceloop's model instrumentations name the request type only.
        for (request, expected) in [
            ("chat", "llm"),
            ("completion", "llm"),
            ("embedding", "embedding"),
            ("rerank", "reranker"),
        ] {
            assert_eq!(infer_type(&[("llm.request.type", request)]), expected);
        }
        assert_eq!(
            infer_type(&[
                ("traceloop.span.kind", "task"),
                ("llm.request.type", "chat")
            ]),
            "chain"
        );
        assert_eq!(infer_type(&[("llm.request.type", "unknown")]), "chain");
        for (kind, expected) in [
            ("generation", "llm"),
            ("embedding", "embedding"),
            ("tool", "tool"),
            ("retriever", "retriever"),
            ("span", "chain"),
            ("event", "chain"),
        ] {
            assert_eq!(infer_type(&[("langfuse.observation.type", kind)]), expected);
        }
    }

    #[test]
    fn defaults_to_chain_and_ignores_empty_values() {
        assert_eq!(infer_type(&[]), "chain");
        assert_eq!(
            infer_type(&[
                ("langsmith.span.kind", ""),
                ("gen_ai.operation.name", "chat")
            ]),
            "llm"
        );
    }

    #[test]
    fn run_types_serialize_as_strings() {
        let run_type = RunType::new("llm");
        assert_eq!(serde_json::to_string(&run_type).unwrap(), "\"llm\"");
        assert!(run_type.counts_toward_totals());
        assert!(!RunType::chain().counts_toward_totals());
        assert_eq!(RunType::from("tool").to_string(), "tool");
    }

    #[test]
    fn the_debug_form_names_the_type() {
        assert_eq!(
            format!("{:?}", RunType::from("custom")),
            "RunType(\"custom\")"
        );
    }

    #[test]
    fn vercel_ai_operations_name_their_runs() {
        for (operation, expected) in [
            ("ai.generateText.doGenerate", "llm"),
            ("ai.streamText.doStream", "llm"),
            ("ai.generateObject.doGenerate", "llm"),
            ("ai.streamObject.doStream", "llm"),
            ("ai.embed.doEmbed", "embedding"),
            ("ai.embedMany.doEmbed", "embedding"),
            ("ai.toolCall", "tool"),
            ("ai.unknown", "chain"),
        ] {
            assert_eq!(
                infer_type(&[("ai.operationId", operation)]),
                expected,
                "{operation}"
            );
        }
    }

    #[test]
    fn chain_operations_win_over_a_later_attribute() {
        for operation in ["create_agent", "invoke_workflow", "plan"] {
            assert_eq!(
                infer_type(&[
                    ("gen_ai.operation.name", operation),
                    ("ai.operationId", "ai.toolCall")
                ]),
                "chain"
            );
        }
    }

    #[test]
    fn only_a_span_no_rule_types_is_left_unclassified() {
        let classify = |attributes: &[(&str, &str)]| {
            let map: HashMap<&str, &str> = attributes.iter().copied().collect();
            classify_otlp_run_type(|name| map.get(name).copied())
        };
        for unanswered in [
            &[][..],
            &[("gen_ai.operation.name", "teleport")][..],
            &[("traceloop.span.kind", "unknown")][..],
            &[("llm.request.type", "unknown")][..],
            &[("langsmith.span.kind", "")][..],
        ] {
            assert_eq!(classify(unanswered), None, "{unanswered:?}");
        }
        // A rule that answers `chain` is an answer: an unlisted Vercel AI SDK
        // operation and any other Langfuse observation type stay chains.
        for answered in [
            ("ai.operationId", "ai.unknown"),
            ("langfuse.observation.type", "span"),
            ("gen_ai.operation.name", "plan"),
        ] {
            assert_eq!(
                classify(&[answered]),
                Some(InferredRunType::plain("chain")),
                "{answered:?}"
            );
        }
        assert_eq!(
            classify(&[("gen_ai.operation.name", "chat")]),
            Some(InferredRunType::plain("llm"))
        );
    }
}
