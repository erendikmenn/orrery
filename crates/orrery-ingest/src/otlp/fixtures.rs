//! The mapping rules against OTLP requests captured from real
//! instrumentations (`fixtures/otlp/README.md`): one test per convention.

use orrery_core::run::{EventKind, Payload};
use orrery_core::usage::{CostUsage, TokenUsage};
use serde_json::{Value as Json, json};

use super::json;
use super::normalize::{NormalizedSpan, normalize};

/// A fixture normalized under the default identity redaction.
fn redacted_spans(name: &str) -> Vec<NormalizedSpan> {
    let path = format!("{}/fixtures/otlp/{name}.json", env!("CARGO_MANIFEST_DIR"));
    let body = std::fs::read(path).unwrap();
    let mut decoded = json::decode(&body).unwrap();
    let keys = orrery_core::redaction::RedactionPolicy::default().effective();
    let redactions = super::redact::redact(&mut decoded.request, &keys);
    super::normalize::normalize_redacted(&decoded.request, &redactions)
        .into_iter()
        .map(|span| span.unwrap())
        .collect()
}

/// Decodes and normalizes a fixture; every span must be accepted.
fn spans(name: &str) -> Vec<NormalizedSpan> {
    let path = format!("{}/fixtures/otlp/{name}.json", env!("CARGO_MANIFEST_DIR"));
    let body = std::fs::read(path).unwrap();
    let decoded = json::decode(&body).unwrap();
    assert_eq!(decoded.rejected, [], "{name}");
    normalize(&decoded.request)
        .into_iter()
        .map(|span| span.unwrap())
        .collect()
}

fn named<'a>(spans: &'a [NormalizedSpan], name: &str) -> &'a NormalizedSpan {
    spans
        .iter()
        .find(|span| span.fields.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("no span named {name}"))
}

fn payload(payload: Option<&Payload>) -> Json {
    serde_json::from_str(&payload.expect("payload").text).unwrap()
}

fn run_type(span: &NormalizedSpan) -> &str {
    span.fields.run_type.as_ref().unwrap().as_str()
}

fn usage(span: &NormalizedSpan) -> Json {
    serde_json::from_str(span.fields.usage_details.as_ref().unwrap()).unwrap()
}

fn attributes(span: &NormalizedSpan) -> Json {
    serde_json::from_str(span.fields.attributes.as_ref().unwrap()).unwrap()
}

/// The parent of `child` is `parent`, in the same trace.
fn assert_child(child: &NormalizedSpan, parent: &NormalizedSpan) {
    assert_eq!(child.trace_id, parent.trace_id);
    assert_eq!(child.fields.parent_run_id, Some(parent.run_id));
}

#[test]
fn gen_ai_semantic_conventions() {
    let spans = spans("gen-ai");
    let agent = named(&spans, "invoke_agent assistant");
    let chat = named(&spans, "chat anthropic/claude-haiku-5.5");
    assert_child(chat, agent);
    assert_eq!(agent.fields.parent_run_id, None);
    assert_eq!(run_type(agent), "chain");
    assert_eq!(agent.fields.metadata.as_ref().unwrap()["ls_agent"], "true");
    assert_eq!(agent.fields.thread_id.as_deref(), Some("conv-fixture-1"));

    assert_eq!(run_type(chat), "llm");
    assert_eq!(chat.kind, EventKind::End);
    assert!(chat.fields.end_time.unwrap() > chat.start_time);
    assert_eq!(
        chat.fields.model.as_deref(),
        Some("anthropic/claude-haiku-5.5")
    );
    assert_eq!(chat.fields.provider.as_deref(), Some("openai"));
    assert_eq!(
        payload(chat.fields.inputs.as_ref()),
        json!({"messages": [
            {"role": "system", "parts": [{"type": "text", "content": "Answer in one word."}]},
            {"role": "user", "parts": [{"type": "text", "content": "Say ok"}]},
        ]})
    );
    let outputs = payload(chat.fields.outputs.as_ref());
    assert_eq!(outputs["messages"][0]["role"], "assistant");
    assert_eq!(outputs["messages"][0]["finish_reason"], "stop");
    assert_eq!(outputs["messages"][0]["parts"][0]["content"], "Ok");
    assert_eq!(
        (
            chat.fields.tokens.prompt_tokens,
            chat.fields.tokens.completion_tokens,
            chat.fields.tokens.total_tokens
        ),
        (Some(20), Some(5), Some(25))
    );
    let extra = payload(chat.fields.extra.as_ref());
    assert_eq!(
        extra["metadata"]["ls_model_name"],
        "anthropic/claude-haiku-5.5"
    );
    assert_eq!(extra["invocation_params"], json!({"max_tokens": 5}));
    let raw = attributes(chat);
    assert_eq!(raw["kind"], "client");
    assert_eq!(raw["scope"]["name"], "opentelemetry.util.genai.handler");
    assert_eq!(raw["resource"]["service.name"], "fixture-openai-v2");
    assert_eq!(raw["span"]["openai.response.service_tier"], "default");
    assert_eq!(chat.fields.error, None);
}

#[test]
fn openinference() {
    let spans = spans("openinference");
    let agent = named(&spans, "agent");
    let tool = named(&spans, "lookup");
    let llm = named(&spans, "ChatCompletion");
    assert_child(tool, agent);
    assert_child(llm, agent);

    assert_eq!(run_type(agent), "chain");
    assert_eq!(agent.fields.metadata.as_ref().unwrap()["ls_agent"], "true");
    assert_eq!(
        payload(agent.fields.inputs.as_ref()),
        json!({"question": "Say ok"})
    );
    assert_eq!(
        payload(agent.fields.outputs.as_ref()),
        json!({"output": "Ok"})
    );

    assert_eq!(run_type(tool), "tool");
    assert_eq!(payload(tool.fields.inputs.as_ref()), json!({"input": "ok"}));
    assert_eq!(
        payload(tool.fields.outputs.as_ref()),
        json!({"output": "found"})
    );

    assert_eq!(run_type(llm), "llm");
    assert_eq!(
        llm.fields.model.as_deref(),
        Some("anthropic/claude-haiku-5.5")
    );
    assert_eq!(llm.fields.provider.as_deref(), Some("openai"));
    // input.value (the request) wins over the flattened messages.
    let inputs = payload(llm.fields.inputs.as_ref());
    assert_eq!(
        inputs["messages"][1],
        json!({"role": "user", "content": "Say ok"})
    );
    assert_eq!(inputs["max_tokens"], 5);
    let outputs = payload(llm.fields.outputs.as_ref());
    assert_eq!(outputs["choices"][0]["message"]["content"], "Ok");
    assert_eq!(llm.fields.tokens.total_tokens, Some(25));
    assert_eq!(
        usage(llm)["input_token_details"],
        json!({"audio": 0, "cache_creation": 0, "cache_read": 0})
    );
    assert_eq!(
        usage(llm)["output_token_details"],
        json!({"audio": 0, "reasoning": 0})
    );
    assert_eq!(llm.fields.thread_id.as_deref(), Some("session-oi-1"));
    assert_eq!(
        llm.fields.tags,
        Some(vec!["fixture".to_owned(), "openinference".to_owned()])
    );
    let metadata = llm.fields.metadata.as_ref().unwrap();
    assert_eq!(
        (metadata["team"].as_str(), metadata["attempt"].as_str()),
        ("evals", "2")
    );
    assert_eq!(
        payload(llm.fields.extra.as_ref())["invocation_params"],
        json!({"model": "anthropic/claude-haiku-5.5", "max_tokens": 5})
    );
}

#[test]
fn langfuse() {
    let spans = spans("langfuse");
    let root = named(&spans, "answer");
    let tool = named(&spans, "lookup");
    let generation = named(&spans, "OpenAI-generation");
    assert_child(tool, root);
    assert_child(generation, root);

    assert_eq!(run_type(root), "chain");
    assert_eq!(
        payload(root.fields.inputs.as_ref()),
        json!({"args": ["Say ok"], "kwargs": {}})
    );
    assert_eq!(
        payload(root.fields.outputs.as_ref()),
        json!({"output": "ok"})
    );
    assert_eq!(run_type(tool), "tool");
    assert_eq!(
        payload(tool.fields.outputs.as_ref()),
        json!({"found": "ok"})
    );

    assert_eq!(run_type(generation), "llm");
    assert_eq!(
        generation.fields.model.as_deref(),
        Some("anthropic/claude-haiku-5.5")
    );
    assert_eq!(
        payload(generation.fields.inputs.as_ref()),
        json!({"messages": [
            {"role": "system", "content": "Answer in one word."},
            {"role": "user", "content": "Say ok"},
        ]})
    );
    assert_eq!(
        payload(generation.fields.outputs.as_ref()),
        json!({"role": "assistant", "content": "ok"})
    );
    // The usage is the OpenAI usage object the wrapper reported.
    assert_eq!(generation.fields.tokens.prompt_tokens, Some(20));
    assert_eq!(generation.fields.tokens.total_tokens, Some(24));
    assert_eq!(
        generation.fields.cost.total_cost,
        orrery_core::usage::Usd::from_dollars(4e-6)
    );
    assert_eq!(
        payload(generation.fields.extra.as_ref())["invocation_params"]["max_tokens"],
        5
    );
    for span in [root, tool, generation] {
        assert_eq!(span.fields.thread_id.as_deref(), Some("session-lf-1"));
        assert_eq!(
            span.fields.tags,
            Some(vec!["fixture".to_owned(), "langfuse".to_owned()])
        );
        // Langfuse sends metadata values as JSON text.
        assert_eq!(span.fields.metadata.as_ref().unwrap()["team"], "evals");
    }
}

#[test]
fn traceloop() {
    let spans = spans("traceloop");
    let workflow = named(&spans, "answer_workflow");
    let task = named(&spans, "ask_model");
    let chat = named(&spans, "openai.chat");
    assert_child(task, workflow);
    assert_child(chat, task);

    assert_eq!(run_type(workflow), "chain");
    assert_eq!(run_type(task), "chain");
    assert_eq!(
        payload(workflow.fields.inputs.as_ref()),
        json!({"args": ["Say ok"], "kwargs": {}})
    );
    assert_eq!(
        payload(workflow.fields.outputs.as_ref()),
        json!({"answer": "Ok"})
    );
    assert_eq!(
        payload(task.fields.outputs.as_ref()),
        json!({"output": "Ok"})
    );

    assert_eq!(run_type(chat), "llm");
    assert_eq!(chat.fields.model.as_deref(), Some("claude-haiku-5.5"));
    assert_eq!(chat.fields.provider.as_deref(), Some("openrouter"));
    assert_eq!(
        payload(chat.fields.inputs.as_ref())["messages"][1]["parts"][0]["content"],
        "Say ok"
    );
    assert_eq!(chat.fields.tokens.total_tokens, Some(25));
    assert_eq!(usage(chat)["input_token_details"], json!({"cache_read": 0}));
    assert_eq!(usage(chat)["output_token_details"], json!({"reasoning": 0}));
    for span in [workflow, task, chat] {
        let metadata = span.fields.metadata.as_ref().unwrap();
        assert_eq!(metadata["user_id"], "user-7");
        assert_eq!(metadata["conversation"], "conv-traceloop-1");
    }
}

#[test]
fn traceloop_indexed_messages() {
    let spans = spans("traceloop-ollama");
    let workflow = named(&spans, "local_chat");
    let chat = named(&spans, "ollama.chat");
    assert_child(chat, workflow);
    assert_eq!(run_type(workflow), "chain");
    // Traceloop's model instrumentations only name the request type.
    assert_eq!(run_type(chat), "llm");
    assert_eq!(chat.fields.model.as_deref(), Some("llama3.2"));
    assert_eq!(chat.fields.provider.as_deref(), Some("Ollama"));
    assert_eq!(
        payload(chat.fields.inputs.as_ref()),
        json!({"messages": [
            {"role": "system", "content": "Answer in one word."},
            {"role": "user", "content": "Say ok"},
        ]})
    );
    assert_eq!(
        payload(chat.fields.outputs.as_ref()),
        json!({"messages": [{"role": "assistant", "content": "ok"}]})
    );
    assert_eq!(
        (
            chat.fields.tokens.prompt_tokens,
            chat.fields.tokens.completion_tokens,
            chat.fields.tokens.total_tokens
        ),
        (Some(21), Some(2), Some(23))
    );
    // The session association property is the thread.
    assert_eq!(
        workflow.fields.thread_id.as_deref(),
        Some("session-tl-ollama")
    );
    assert_eq!(chat.fields.thread_id.as_deref(), Some("session-tl-ollama"));
    assert_eq!(
        payload(workflow.fields.outputs.as_ref()),
        json!({"output": "ok"})
    );
}

#[test]
fn langsmith_otel_exporter() {
    let spans = spans("langsmith");
    let pipeline = named(&spans, "pipeline");
    let tool = named(&spans, "lookup");
    let llm = named(&spans, "ChatOpenAI");
    let failing = named(&spans, "failing");
    assert_child(tool, pipeline);
    assert_child(llm, pipeline);
    // langsmith 0.14.13 starts a root span in the current OTel context
    // (none here), so its ids are fresh OTel ids, not the run's UUID.
    assert_eq!(pipeline.fields.parent_run_id, None);
    assert_ne!(pipeline.run_id.as_uuid(), pipeline.trace_id.as_uuid());
    assert_eq!(failing.fields.parent_run_id, None);

    for span in [pipeline, tool, llm, failing] {
        assert_eq!(
            span.project.session_name.as_deref(),
            Some("fixture-langsmith-otel")
        );
    }
    assert_eq!(run_type(pipeline), "chain");
    assert_eq!(run_type(tool), "tool");
    assert_eq!(run_type(llm), "llm");
    assert_eq!(
        payload(pipeline.fields.inputs.as_ref()),
        json!({"question": "Say ok"})
    );
    assert_eq!(
        payload(pipeline.fields.outputs.as_ref()),
        json!({"output": "ok"})
    );
    assert_eq!(payload(tool.fields.inputs.as_ref()), json!({"term": "ok"}));
    assert_eq!(
        pipeline.fields.tags,
        Some(vec!["fixture".to_owned(), "otel".to_owned()])
    );
    assert_eq!(pipeline.fields.thread_id.as_deref(), Some("thread-ls-1"));
    assert_eq!(pipeline.fields.metadata.as_ref().unwrap()["team"], "evals");
    // gen_ai.system's placeholder does not become ls_provider of a chain.
    assert_eq!(
        pipeline
            .fields
            .metadata
            .as_ref()
            .unwrap()
            .get("ls_provider"),
        None
    );

    assert_eq!(
        llm.fields.model.as_deref(),
        Some("anthropic/claude-haiku-5.5")
    );
    assert_eq!(llm.fields.provider.as_deref(), Some("openai"));
    assert_eq!(
        (
            llm.fields.tokens.prompt_tokens,
            llm.fields.tokens.completion_tokens
        ),
        (Some(20), Some(4))
    );
    let inputs = payload(llm.fields.inputs.as_ref());
    assert_eq!(
        inputs["messages"][0],
        json!({"role": "system", "content": "Answer in one word."})
    );
    assert_eq!(
        payload(llm.fields.outputs.as_ref())["choices"][0]["message"]["content"],
        "ok"
    );

    let error = payload(failing.fields.error.as_ref());
    assert!(
        error
            .as_str()
            .unwrap()
            .starts_with("Exception: ValueError('boom')"),
        "{error}"
    );
    assert_eq!(
        payload(failing.fields.events.as_ref())[0]["name"],
        "exception"
    );
}

#[test]
fn vercel_ai_sdk_native_telemetry() {
    let spans = spans("vercel-ai");
    let named_all = |name: &str| -> Vec<&NormalizedSpan> {
        spans
            .iter()
            .filter(|span| span.fields.name.as_deref() == Some(name))
            .collect()
    };

    // A plain call: the operation around it stays a chain, so the usage it
    // repeats counts once, on the model call.
    let call = named_all("ai.generateText.doGenerate")[0];
    let operation = spans
        .iter()
        .find(|span| Some(span.run_id) == call.fields.parent_run_id)
        .unwrap();
    assert_eq!(run_type(call), "llm");
    assert_eq!(run_type(operation), "chain");
    assert_eq!(operation.fields.name.as_deref(), Some("ai.generateText"));
    assert_eq!(operation.fields.tokens.prompt_tokens, None);
    assert_eq!(operation.fields.model, None);
    assert_eq!(call.fields.model.as_deref(), Some("stub-model-2026"));
    assert_eq!(call.fields.provider.as_deref(), Some("lab.chat"));
    assert_eq!(call.fields.tokens.prompt_tokens, Some(11));
    assert_eq!(call.fields.tokens.completion_tokens, Some(2));
    assert_eq!(call.fields.metadata.as_ref().unwrap()["team"], "lab");
    let inputs = payload(call.fields.inputs.as_ref());
    assert_eq!(inputs["messages"][0]["role"], "system");
    assert_eq!(inputs["messages"][1]["role"], "user");
    assert_eq!(
        payload(call.fields.outputs.as_ref()),
        json!({"output": "shipped"})
    );
    assert_eq!(
        payload(operation.fields.inputs.as_ref()),
        json!({"system": "Answer briefly.", "prompt": "Copy: shipped"})
    );
    assert_eq!(
        payload(operation.fields.outputs.as_ref()),
        json!({"output": "shipped"})
    );

    // Streaming, with the first token's time.
    let streamed = named(&spans, "ai.streamText.doStream");
    assert_eq!(run_type(streamed), "llm");
    assert!(streamed.fields.first_token_time.unwrap() >= streamed.start_time);

    // A tool call, and the step that asked for it.
    let tool = named(&spans, "ai.toolCall");
    assert_eq!(run_type(tool), "tool");
    assert_eq!(payload(tool.fields.inputs.as_ref()), json!({"order": "A1"}));
    assert_eq!(
        payload(tool.fields.outputs.as_ref()),
        json!({"order": "A1", "status": "shipped"})
    );
    let asked = named_all("ai.generateText.doGenerate")[1];
    assert_eq!(
        payload(asked.fields.outputs.as_ref())["output"][0]["toolName"],
        "lookup"
    );

    // An embedding: its model from the SDK's attributes, its tokens as input.
    let embedding = named(&spans, "ai.embed.doEmbed");
    assert_eq!(run_type(embedding), "embedding");
    assert_eq!(embedding.fields.model.as_deref(), Some("stub-embed"));
    assert_eq!(embedding.fields.provider.as_deref(), Some("lab.embedding"));
    assert_eq!(embedding.fields.tokens.prompt_tokens, Some(3));
    assert_eq!(
        payload(embedding.fields.inputs.as_ref()),
        json!({"input": ["shipped"]})
    );
    assert_eq!(run_type(named(&spans, "ai.embed")), "chain");
}

#[test]
fn records_of_earlier_rules_replay_without_the_ai_sdk_mapping() {
    let path = format!(
        "{}/fixtures/otlp/vercel-ai.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let decoded = json::decode(&std::fs::read(path).unwrap()).unwrap();
    let spans: Vec<NormalizedSpan> = crate::json::with_mapping_rules(4, || {
        normalize(&decoded.request)
            .into_iter()
            .map(|span| span.unwrap())
            .collect()
    });
    let call = named(&spans, "ai.generateText.doGenerate");
    assert_eq!(run_type(call), "chain");
    assert_eq!(call.fields.inputs, None);
    assert_eq!(call.fields.outputs, None);
    assert!(!call.fields.metadata.as_ref().unwrap().contains_key("team"));
    // What rules 4 read itself is unchanged.
    assert_eq!(call.fields.model.as_deref(), Some("stub-model-2026"));
    assert_eq!(run_type(named(&spans, "ai.toolCall")), "chain");
}

/// An older producer keeps its coverage after the lab moved past this release.
#[test]
fn pydantic_ai_2_0_0_native_telemetry() {
    let spans = spans("pydantic-ai-2.0.0");
    assert_eq!(spans.len(), 5);
    let agent = named(&spans, "invoke_agent agent");
    let tool = named(&spans, "execute_tool lookup_order");
    let chats: Vec<&NormalizedSpan> = spans
        .iter()
        .filter(|span| span.fields.name.as_deref() == Some("chat gpt-4o-mini"))
        .collect();
    assert_eq!(chats.len(), 3);

    assert_eq!(agent.fields.parent_run_id, None);
    assert_eq!(run_type(agent), "chain");
    assert_eq!(agent.fields.metadata.as_ref().unwrap()["ls_agent"], "true");
    // The aggregate on the root is not a usage of its own: nothing counts twice.
    assert_eq!(agent.fields.tokens.prompt_tokens, None);
    assert_eq!(agent.fields.tokens.completion_tokens, None);
    assert_child(tool, agent);
    assert_eq!(run_type(tool), "tool");
    for chat in &chats {
        assert_child(chat, agent);
        assert_eq!(run_type(chat), "llm");
        assert_eq!(chat.fields.model.as_deref(), Some("gpt-4o-mini"));
        assert_eq!(chat.fields.provider.as_deref(), Some("openai"));
        assert_eq!(chat.fields.thread_id, agent.fields.thread_id);
    }

    assert_eq!(
        chats
            .iter()
            .map(|chat| (
                chat.fields.tokens.prompt_tokens,
                chat.fields.tokens.completion_tokens,
                usage(chat)["input_token_details"]["cache_read"].clone()
            ))
            .collect::<Vec<_>>(),
        [
            (Some(84), Some(15), json!(16)),
            (Some(124), Some(16), json!(32)),
            (Some(164), Some(17), json!(48)),
        ]
    );

    // The first output is a tool call, and the refused one is answered in the
    // last request: a validation retry stays readable in the stored messages.
    let first = payload(chats[0].fields.outputs.as_ref());
    assert_eq!(first["messages"][0]["role"], "assistant");
    assert_eq!(first["messages"][0]["parts"][0]["type"], "tool_call");
    assert_eq!(first["messages"][0]["parts"][0]["name"], "lookup_order");
    let inputs = payload(chats[2].fields.inputs.as_ref());
    let refusal = &inputs["messages"][4]["parts"][0];
    assert_eq!(refusal["type"], "tool_call_response");
    assert_eq!(refusal["name"], "final_result");
    assert!(
        refusal["result"]
            .as_str()
            .unwrap()
            .ends_with("Fix the errors and try again."),
    );
    let last = payload(chats[2].fields.outputs.as_ref());
    assert_eq!(
        last["messages"][0]["parts"][0]["arguments"],
        r#"{"status": "shipped"}"#
    );
    let raw = attributes(chats[2]);
    assert_eq!(raw["scope"]["name"], "pydantic-ai");
    assert_eq!(raw["scope"]["version"], "2.0.0");
    assert_eq!(raw["span"]["gen_ai.usage.details.reasoning_tokens"], 6);
}

#[test]
fn a_claude_shaped_export_loses_identity_and_keeps_pseudonyms() {
    let spans = redacted_spans("claude-code-synthetic");
    assert_eq!(spans.len(), 2);
    let llm = named(&spans, "claude_code.llm_request");
    let raw = attributes(llm);
    let text = raw.to_string();
    assert!(!text.contains("example.invalid"), "{text}");
    assert!(raw["span"].get("user.email").is_none(), "{raw}");
    assert!(raw["span"].get("user.account_id").is_none(), "{raw}");
    assert!(raw["span"].get("user.account_uuid").is_none(), "{raw}");
    // Pseudonymous identifiers stay by default.
    assert_eq!(raw["span"]["user.id"], "acct-subject-1");
    assert_eq!(raw["span"]["organization.id"], "org-1");
    assert_eq!(llm.fields.thread_id.as_deref(), Some("session-1"));
    assert_eq!(
        raw["redacted"],
        json!({
            "span": ["user.account_id", "user.account_uuid", "user.email"],
            "events": ["user.email"],
        })
    );
    // The email is gone from the span event stored in `events` as well.
    let events = llm.fields.events.as_ref().unwrap().text.clone();
    assert!(!events.contains("example.invalid"), "{events}");
    assert!(events.contains("accept"), "{events}");
}

/// The native exports keep no id a provider minted (RL-010,
/// `fixtures/otlp/README.md`): every request, message, response, tool-use and
/// call id is synthetic, and a tool span still names the tool use of the
/// execution under it.
#[test]
fn native_fixtures_hold_only_synthetic_provider_ids() {
    fn strings<'a>(value: &'a Json, found: &mut Vec<&'a str>) {
        match value {
            Json::String(text) => found.push(text),
            Json::Array(items) => items.iter().for_each(|item| strings(item, found)),
            Json::Object(map) => map.values().for_each(|item| strings(item, found)),
            _ => {}
        }
    }
    let mut minted = 0;
    for name in ["claude-code", "codex"] {
        let path = format!("{}/fixtures/otlp/{name}.json", env!("CARGO_MANIFEST_DIR"));
        let raw: Json = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let mut found = Vec::new();
        strings(&raw, &mut found);
        for text in found {
            for prefix in ["req_", "msg_", "resp_", "toolu_", "call_"] {
                if let Some(rest) = text.strip_prefix(prefix) {
                    assert!(rest.starts_with("fixture"), "{name}: {text}");
                    minted += 1;
                }
            }
        }
    }
    assert!(minted > 0);
    let spans = spans("claude-code");
    let tool_use = |name: &str| -> Vec<Json> {
        spans
            .iter()
            .filter(|span| span.fields.name.as_deref() == Some(name))
            .map(|span| attributes(span)["span"]["tool_use_id"].clone())
            .collect()
    };
    let tools = tool_use("claude_code.tool");
    assert_eq!(tools.len(), 2);
    assert_ne!(tools[0], tools[1]);
    assert_eq!(tool_use("claude_code.tool.execution"), [tools[0].clone()]);
    let execution = named(&spans, "claude_code.tool.execution");
    assert_eq!(
        attributes(execution)["span"]["gen_ai.tool.call.id"],
        tools[0]
    );
}

/// Claude Code's native export (2.1.291 and 2.1.319): its model calls are
/// model runs by producer profile, with the input summed from its own token
/// names, and nothing else changes type.
#[test]
fn claude_code_model_calls_are_model_runs_by_profile() {
    let spans = spans("claude-code");
    assert_eq!(spans.len(), 9);
    let calls: Vec<&NormalizedSpan> = spans
        .iter()
        .filter(|span| span.fields.name.as_deref() == Some("claude_code.llm_request"))
        .collect();
    assert_eq!(calls.len(), 3);
    let mut tokens = Vec::new();
    for call in &calls {
        assert_eq!(run_type(call), "llm");
        assert_eq!(call.fields.model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(call.fields.provider.as_deref(), Some("anthropic"));
        let details = usage(call);
        tokens.push((
            call.fields.tokens.prompt_tokens,
            call.fields.tokens.completion_tokens,
            call.fields.tokens.total_tokens,
            details["input_token_details"].clone(),
        ));
        // `ttft_ms` after the span's start.
        let first = call.fields.first_token_time.unwrap();
        assert!(first > call.start_time);
        assert!(first < call.fields.end_time.unwrap());
    }
    assert_eq!(
        tokens,
        [
            // 2.1.291: 2 + 1,577 + 329 in, 205 out.
            (
                Some(1_908),
                Some(205),
                Some(2_113),
                json!({"cache_read": 1_577, "cache_creation": 329})
            ),
            // 2 + 1,906 + 8,992 in, 369 out.
            (
                Some(10_900),
                Some(369),
                Some(11_269),
                json!({"cache_read": 1_906, "cache_creation": 8_992})
            ),
            // 2.1.319 sends a cache read of 0 as 0: the sum holds.
            (
                Some(2_357),
                Some(95),
                Some(2_452),
                json!({"cache_read": 0, "cache_creation": 2_355})
            ),
        ]
    );
    assert_eq!(
        calls[0].fields.first_token_time,
        Some(calls[0].start_time.saturating_add_micros(662_000))
    );
    // The interaction carries no usage and stays a chain; 2.1.319 names it an
    // agent and its tools by operation, which earlier rules read as before.
    for span in &spans {
        let name = span.fields.name.as_deref().unwrap();
        if name != "claude_code.llm_request" {
            assert_ne!(run_type(span), "llm", "{name}");
            assert!(span.fields.tokens.is_empty(), "{name}");
        }
    }
    let raw = attributes(calls[2]);
    assert_eq!(raw["scope"]["name"], "com.anthropic.claude_code.tracing");
    assert_eq!(raw["resource"]["service.version"], "2.1.319");
    let tools: Vec<&str> = spans
        .iter()
        .filter(|span| span.fields.name.as_deref() == Some("claude_code.tool"))
        .map(run_type)
        .collect();
    assert_eq!(tools, ["chain", "tool"]);
}

/// Codex's native export (0.166.0-alpha.6 and 0.167.0): the span with
/// `codex.usage.total_tokens` is the model run; its sibling handlers, the
/// sampling request that names the model and the turn that repeats the usage
/// stay chains, so the turn's tokens count once.
#[test]
fn codex_usage_spans_are_model_runs_by_profile() {
    let spans = spans("codex");
    assert_eq!(spans.len(), 11);
    let calls: Vec<&NormalizedSpan> = spans
        .iter()
        .filter(|span| run_type(span) == "llm")
        .collect();
    assert_eq!(calls.len(), 3);
    for call in &calls {
        assert_eq!(call.fields.name.as_deref(), Some("handle_responses"));
        // The usage span names no model, so it is not priced.
        assert_eq!(call.fields.model, None);
        assert_eq!(call.fields.cost, CostUsage::default());
    }
    assert_eq!(
        calls
            .iter()
            .map(|call| (
                call.fields.tokens.prompt_tokens,
                call.fields.tokens.completion_tokens,
                usage(call)["input_token_details"].clone(),
                usage(call).get("output_token_details").cloned(),
            ))
            .collect::<Vec<_>>(),
        [
            (
                Some(17_827),
                Some(85),
                json!({"cache_read": 11_392, "cache_creation": 0}),
                Some(json!({"reasoning": 0}))
            ),
            (
                Some(13_809),
                Some(6),
                json!({"cache_read": 11_392, "cache_creation": 0}),
                Some(json!({"reasoning": 0}))
            ),
            (
                Some(18_106),
                Some(129),
                json!({"cache_read": 17_152, "cache_creation": 0}),
                Some(json!({"reasoning": 108}))
            ),
        ]
    );
    let sampling = named(&spans, "try_run_sampling_request");
    assert_eq!(run_type(sampling), "chain");
    assert_eq!(sampling.fields.tokens, TokenUsage::default());
    let turn = named(&spans, "session_task.turn");
    assert_eq!(run_type(turn), "chain");
    // `codex.turn.token_usage.*` repeats the turn's calls and is never read.
    assert_eq!(turn.fields.tokens, TokenUsage::default());
    assert_eq!(turn.fields.usage_details, None);
    let siblings: Vec<&NormalizedSpan> = spans
        .iter()
        .filter(|span| {
            span.fields.name.as_deref() == Some("handle_responses") && run_type(span) != "llm"
        })
        .collect();
    assert_eq!(siblings.len(), 1);
    assert_eq!(run_type(siblings[0]), "chain");
    assert_eq!(siblings[0].fields.usage_details, None);
    // The model run is a child of its stream, in the sampling request.
    let stream = named(&spans, "receiving_stream");
    assert_child(calls[0], stream);
    assert_child(stream, sampling);
}

/// Records archived under rules 6 replay without the producer table: the
/// calls stay chains and Claude's own token names read nothing.
#[test]
fn records_of_earlier_rules_replay_without_the_producer_profiles() {
    for (name, call) in [
        ("claude-code", "claude_code.llm_request"),
        ("codex", "handle_responses"),
    ] {
        let path = format!("{}/fixtures/otlp/{name}.json", env!("CARGO_MANIFEST_DIR"));
        let decoded = json::decode(&std::fs::read(path).unwrap()).unwrap();
        let spans: Vec<NormalizedSpan> = crate::json::with_mapping_rules(6, || {
            normalize(&decoded.request)
                .into_iter()
                .map(|span| span.unwrap())
                .collect()
        });
        assert!(spans.iter().all(|span| run_type(span) != "llm"), "{name}");
        let calls: Vec<&NormalizedSpan> = spans
            .iter()
            .filter(|span| span.fields.name.as_deref() == Some(call))
            .collect();
        assert!(!calls.is_empty());
        if name == "claude-code" {
            for call in calls {
                assert!(call.fields.tokens.is_empty());
                assert_eq!(call.fields.usage_details, None);
                assert_eq!(call.fields.first_token_time, None);
            }
        } else {
            // Rules 6 read Codex's standard names already, without the
            // reasoning detail.
            let call = calls
                .iter()
                .find(|span| span.fields.usage_details.is_some())
                .unwrap();
            assert_eq!(call.fields.tokens.prompt_tokens, Some(17_827));
            assert!(usage(call).get("output_token_details").is_none());
        }
    }
}
