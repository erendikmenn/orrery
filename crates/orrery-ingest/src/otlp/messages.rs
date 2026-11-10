//! A span's inputs and outputs (`docs/contracts/data-model.md` section
//! 4.1): the first source that is present, in the order of
//! [`INPUT_RULES`] and [`OUTPUT_RULES`].
//!
//! Instrumentations carry the same content in different shapes:
//!
//! - one attribute with JSON text (OpenInference `input.value`, the
//!   LangSmith exporter's `gen_ai.prompt`, Langfuse's and Traceloop's
//!   entity inputs); JSON is parsed, other text kept as a string;
//! - structured `gen_ai` messages (`gen_ai.input.messages`, a JSON array as
//!   text or as an array value);
//! - messages flattened into indexed attributes
//!   (`llm.input_messages.0.message.role`, `gen_ai.prompt.0.content`),
//!   which are unflattened into objects;
//! - span events of older `gen_ai` conventions (`gen_ai.user.message`,
//!   `gen_ai.choice`, `gen_ai.content.prompt`).
//!
//! The result is always a JSON object, as LangSmith's `inputs` and
//! `outputs` are: an object as is, a list of chat messages (objects with a
//! `role`) as `{"messages": [...]}`, anything else as `{"input": value}`
//! (`{"output": value}`).

use std::collections::BTreeMap;

use serde_json::{Map, Value as Json};

use super::value::Attributes;

/// A span event, as the rules read it.
pub struct EventView<'a> {
    /// The event name.
    pub name: &'a str,
    /// Its attributes.
    pub attributes: &'a Attributes,
}

/// Where a payload comes from.
#[derive(Clone, Copy, Debug)]
enum Source {
    /// OpenInference `input.value` / `output.value`, parsed as JSON when
    /// the named MIME type attribute says it is JSON.
    MimeTyped(&'static str, &'static str),
    /// Structured `gen_ai` messages, with the system instructions beside
    /// them (inputs only).
    GenAiMessages(&'static str, Option<&'static str>),
    /// One attribute with a value, JSON text parsed.
    Value(&'static str),
    /// One attribute of text, kept as text even when it reads as JSON.
    Text(&'static str),
    /// One attribute holding a list of JSON texts, each parsed.
    JsonList(&'static str),
    /// One attribute on root spans only.
    RootValue(&'static str),
    /// Messages flattened under a prefix (`<prefix><i>.<field>`);
    /// `true` for OpenInference's `message.` wrapper.
    Indexed(&'static str, bool),
    /// OpenInference retrieval documents (`retrieval.documents.<i>.document.*`).
    Documents(&'static str),
    /// A `gen_ai` retrieval query (`{"query": text}`).
    Query(&'static str),
    /// Span events of the older `gen_ai` conventions.
    Events(Direction),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Input,
    Output,
}

/// The sources of `inputs`, in order: the first present wins (mapping
/// rules version 1).
const INPUT_RULES: &[Source] = &[
    Source::MimeTyped("input.value", "input.mime_type"),
    Source::GenAiMessages("gen_ai.input.messages", Some("gen_ai.system_instructions")),
    Source::Value("gen_ai.prompt"),
    Source::Indexed("gen_ai.prompt.", false),
    Source::Indexed("llm.input_messages.", true),
    Source::Value("langfuse.observation.input"),
    Source::RootValue("langfuse.trace.input"),
    Source::Value("traceloop.entity.input"),
    Source::Value("gen_ai.tool.call.arguments"),
    Source::Query("gen_ai.retrieval.query.text"),
    Source::Events(Direction::Input),
];

/// The sources of `outputs`, in order.
const OUTPUT_RULES: &[Source] = &[
    Source::MimeTyped("output.value", "output.mime_type"),
    Source::GenAiMessages("gen_ai.output.messages", None),
    Source::Value("gen_ai.completion"),
    Source::Indexed("gen_ai.completion.", false),
    Source::Indexed("llm.output_messages.", true),
    Source::Documents("retrieval.documents."),
    Source::Value("gen_ai.retrieval.documents"),
    Source::Value("langfuse.observation.output"),
    Source::RootValue("langfuse.trace.output"),
    Source::Value("traceloop.entity.output"),
    Source::Value("gen_ai.tool.call.result"),
    Source::Events(Direction::Output),
];

/// The Vercel AI SDK's sources of `inputs`, after [`INPUT_RULES`].
const AI_SDK_INPUT_RULES: &[Source] = &[
    Source::Value("ai.prompt.messages"),
    Source::Value("ai.prompt"),
    Source::Value("ai.toolCall.args"),
    Source::JsonList("ai.values"),
    Source::Value("ai.value"),
];

/// The Vercel AI SDK's sources of `outputs`, after [`OUTPUT_RULES`].
const AI_SDK_OUTPUT_RULES: &[Source] = &[
    Source::Text("ai.response.text"),
    Source::Value("ai.response.object"),
    Source::Value("ai.response.toolCalls"),
    Source::Value("ai.toolCall.result"),
];

/// The deepest path an indexed attribute name unflattens into; deeper
/// segments stay part of the last key.
const MAX_PATH_SEGMENTS: usize = 16;

/// The span's inputs, if any source provides them.
pub fn inputs(attributes: &Attributes, events: &[EventView<'_>], is_root: bool) -> Option<Json> {
    first(INPUT_RULES, attributes, events, is_root, "input").or_else(|| {
        ai_sdk_rules()
            .then(|| first(AI_SDK_INPUT_RULES, attributes, events, is_root, "input"))
            .flatten()
    })
}

/// The span's outputs, if any source provides them.
pub fn outputs(attributes: &Attributes, events: &[EventView<'_>], is_root: bool) -> Option<Json> {
    first(OUTPUT_RULES, attributes, events, is_root, "output").or_else(|| {
        ai_sdk_rules()
            .then(|| first(AI_SDK_OUTPUT_RULES, attributes, events, is_root, "output"))
            .flatten()
    })
}

/// Whether the rules in force read the Vercel AI SDK's attributes.
pub(crate) fn ai_sdk_rules() -> bool {
    crate::json::mapping_rules() >= super::AI_SDK_RULES
}

fn first(
    rules: &[Source],
    attributes: &Attributes,
    events: &[EventView<'_>],
    is_root: bool,
    key: &str,
) -> Option<Json> {
    rules
        .iter()
        .find_map(|rule| apply(*rule, attributes, events, is_root, key))
}

fn apply(
    rule: Source,
    attributes: &Attributes,
    events: &[EventView<'_>],
    is_root: bool,
    key: &str,
) -> Option<Json> {
    match rule {
        Source::MimeTyped(name, mime) => {
            let value = present(attributes.get(name)?)?;
            let is_json = attributes
                .str(mime)
                .is_some_and(|mime| mime.to_ascii_lowercase().contains("json"));
            Some(match value {
                Json::String(text) if is_json => wrap(parse_text(text), key),
                Json::String(text) => single(key, Json::String(text.clone())),
                other => wrap(other.clone(), key),
            })
        }
        Source::GenAiMessages(name, system) => {
            let messages = attributes.get(name).and_then(present).map(json_value);
            let system = system
                .and_then(|system| attributes.get(system))
                .and_then(present)
                .map(json_value);
            if messages.is_none() && system.is_none() {
                return None;
            }
            let mut object = Map::new();
            if let Some(messages) = messages {
                object.insert("messages".to_owned(), messages);
            }
            if let Some(system) = system {
                object.insert("system".to_owned(), system);
            }
            Some(Json::Object(object))
        }
        Source::Value(name) => Some(wrap(json_value(present(attributes.get(name)?)?), key)),
        Source::Text(name) => Some(single(key, present(attributes.get(name)?)?.clone())),
        Source::JsonList(name) => match present(attributes.get(name)?)? {
            Json::Array(items) => Some(single(
                key,
                Json::Array(items.iter().map(json_value).collect()),
            )),
            other => Some(wrap(json_value(other), key)),
        },
        Source::RootValue(name) if is_root => {
            Some(wrap(json_value(present(attributes.get(name)?)?), key))
        }
        Source::RootValue(_) => None,
        Source::Indexed(prefix, openinference) => {
            let messages = indexed(attributes, prefix)?;
            let messages = if openinference {
                messages.into_iter().map(openinference_message).collect()
            } else {
                messages
            };
            Some(single("messages", Json::Array(messages)))
        }
        Source::Documents(prefix) => {
            let documents = indexed(attributes, prefix)?
                .into_iter()
                .map(|document| unwrap_key(document, "document"))
                .collect();
            Some(single("documents", Json::Array(documents)))
        }
        Source::Query(name) => Some(single("query", json_value(present(attributes.get(name)?)?))),
        Source::Events(direction) => from_events(events, direction, key),
    }
}

/// `value` unless it is `null` or an empty string.
fn present(value: &Json) -> Option<&Json> {
    match value {
        Json::Null => None,
        Json::String(text) if text.is_empty() => None,
        other => Some(other),
    }
}

fn single(key: &str, value: Json) -> Json {
    let mut object = Map::new();
    object.insert(key.to_owned(), value);
    Json::Object(object)
}

/// JSON text parsed (leniently), other text as a string.
pub fn parse_text(text: &str) -> Json {
    crate::json::parse(text.as_bytes()).unwrap_or_else(|_| Json::String(text.to_owned()))
}

/// A value, with JSON text parsed.
fn json_value(value: &Json) -> Json {
    match value {
        Json::String(text) => parse_text(text),
        other => other.clone(),
    }
}

/// Whether `value` is a list of chat messages: objects with a `role`.
fn is_messages(value: &[Json]) -> bool {
    !value.is_empty()
        && value
            .iter()
            .all(|message| message.get("role").is_some_and(Json::is_string))
}

/// A payload object: an object as is, chat messages as
/// `{"messages": [...]}`, anything else as `{key: value}`.
fn wrap(value: Json, key: &str) -> Json {
    match value {
        Json::Object(_) => value,
        Json::Array(items) if is_messages(&items) => single("messages", Json::Array(items)),
        other => single(key, other),
    }
}

/// A tree of unflattened attribute names.
enum Node {
    Leaf(Json),
    Branch(BTreeMap<String, Node>),
}

fn insert(branch: &mut BTreeMap<String, Node>, path: &[&str], value: Json) {
    let Some((head, rest)) = path.split_first() else {
        return;
    };
    if rest.is_empty() {
        // A leaf never replaces a branch: `a.b` and `a.b.c` keep `a.b.c`.
        branch
            .entry((*head).to_owned())
            .or_insert(Node::Leaf(value));
        return;
    }
    let child = branch
        .entry((*head).to_owned())
        .or_insert_with(|| Node::Branch(BTreeMap::new()));
    if let Node::Leaf(_) = child {
        *child = Node::Branch(BTreeMap::new());
    }
    if let Node::Branch(children) = child {
        insert(children, rest, value);
    }
}

/// A branch as JSON: an array when every key is an index (in index
/// order, gaps closed), else an object.
fn finish(branch: BTreeMap<String, Node>) -> Json {
    let indexes: Option<Vec<u64>> = branch.keys().map(|key| key.parse().ok()).collect();
    match indexes {
        Some(indexes) if !branch.is_empty() => {
            let mut items: Vec<(u64, Json)> = indexes
                .into_iter()
                .zip(branch.into_values().map(node_json))
                .collect();
            items.sort_by_key(|(index, _)| *index);
            Json::Array(items.into_iter().map(|(_, item)| item).collect())
        }
        _ => Json::Object(
            branch
                .into_iter()
                .map(|(key, node)| (key, node_json(node)))
                .collect(),
        ),
    }
}

fn node_json(node: Node) -> Json {
    match node {
        Node::Leaf(value) => value,
        Node::Branch(children) => finish(children),
    }
}

/// The objects flattened under `prefix`: `<prefix><i>.<path>` attributes
/// grouped by index `i` (in index order) and unflattened along `path`.
/// `None` when there are none.
fn indexed(attributes: &Attributes, prefix: &str) -> Option<Vec<Json>> {
    let mut items: BTreeMap<u64, BTreeMap<String, Node>> = BTreeMap::new();
    for (rest, value) in attributes.with_prefix(prefix) {
        let Some((index, path)) = rest.split_once('.') else {
            continue;
        };
        let Ok(index) = index.parse::<u64>() else {
            continue;
        };
        let segments: Vec<&str> = path.splitn(MAX_PATH_SEGMENTS, '.').collect();
        if segments.iter().any(|segment| segment.is_empty()) {
            continue;
        }
        insert(items.entry(index).or_default(), &segments, value.clone());
    }
    (!items.is_empty()).then(|| items.into_values().map(finish).collect())
}

/// `value[key]` when `value` is an object holding one, else `value`.
fn unwrap_key(value: Json, key: &str) -> Json {
    match value {
        Json::Object(mut object) if object.get(key).is_some_and(Json::is_object) => {
            object.remove(key).unwrap_or(Json::Null)
        }
        other => other,
    }
}

/// An OpenInference message without its wrappers: `message.*` fields,
/// `tool_calls[].tool_call.*` and `contents[].message_content.*`.
fn openinference_message(message: Json) -> Json {
    let mut message = unwrap_key(message, "message");
    if let Json::Object(object) = &mut message {
        for (list, wrapper) in [("tool_calls", "tool_call"), ("contents", "message_content")] {
            if let Some(Json::Array(items)) = object.get_mut(list) {
                for item in items.iter_mut() {
                    *item = unwrap_key(std::mem::take(item), wrapper);
                }
            }
        }
    }
    message
}

/// The role a message event names.
fn event_role(name: &str) -> Option<&'static str> {
    match name {
        "gen_ai.system.message" => Some("system"),
        "gen_ai.user.message" => Some("user"),
        "gen_ai.assistant.message" => Some("assistant"),
        "gen_ai.tool.message" => Some("tool"),
        _ => None,
    }
}

/// A message from a message event's attributes: every attribute except
/// the provider, JSON text parsed, with the event's role unless one is
/// set.
fn event_message(attributes: &Attributes, role: &str) -> Json {
    let mut message = Map::new();
    for (key, value) in attributes.iter() {
        if matches!(key, "gen_ai.system" | "gen_ai.provider.name") {
            continue;
        }
        message.insert(key.to_owned(), json_value(value));
    }
    message
        .entry("role")
        .or_insert_with(|| Json::String(role.to_owned()));
    Json::Object(message)
}

/// A `gen_ai.choice` event as an output message: its `message` object
/// with `index` and `finish_reason` beside it.
fn choice_message(attributes: &Attributes) -> Json {
    let mut message = match attributes.get("message").map(json_value) {
        Some(Json::Object(object)) => object,
        _ => Map::new(),
    };
    for (key, value) in attributes.iter() {
        if key != "message" && !matches!(key, "gen_ai.system" | "gen_ai.provider.name") {
            message
                .entry(key.to_owned())
                .or_insert_with(|| json_value(value));
        }
    }
    message
        .entry("role")
        .or_insert_with(|| Json::String("assistant".to_owned()));
    Json::Object(message)
}

/// Inputs or outputs from span events: an operation-details event's
/// `gen_ai` messages, a `gen_ai.content.prompt` / `gen_ai.content.completion`
/// event's `gen_ai.prompt` / `gen_ai.completion`, else the message (or
/// choice) events as messages, in order.
fn from_events(events: &[EventView<'_>], direction: Direction, key: &str) -> Option<Json> {
    let (content_event, content_attribute) = match direction {
        Direction::Input => ("gen_ai.content.prompt", "gen_ai.prompt"),
        Direction::Output => ("gen_ai.content.completion", "gen_ai.completion"),
    };
    for event in events {
        if event.name == "gen_ai.client.inference.operation.details" {
            let rule = match direction {
                Direction::Input => Source::GenAiMessages(
                    "gen_ai.input.messages",
                    Some("gen_ai.system_instructions"),
                ),
                Direction::Output => Source::GenAiMessages("gen_ai.output.messages", None),
            };
            if let Some(found) = apply(rule, event.attributes, &[], false, key) {
                return Some(found);
            }
        }
        if event.name == content_event
            && let Some(value) = event.attributes.get(content_attribute).and_then(present)
        {
            return Some(wrap(json_value(value), key));
        }
    }
    let messages: Vec<Json> = events
        .iter()
        .filter_map(|event| match direction {
            Direction::Input => {
                event_role(event.name).map(|role| event_message(event.attributes, role))
            }
            Direction::Output => {
                (event.name == "gen_ai.choice").then(|| choice_message(event.attributes))
            }
        })
        .collect();
    (!messages.is_empty()).then(|| single("messages", Json::Array(messages)))
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use serde_json::json;

    use super::*;
    use crate::otlp::proto::{AnyValue, KeyValue, Value};

    fn attributes(pairs: &[(&str, Json)]) -> Attributes {
        let pairs: Vec<KeyValue> = pairs
            .iter()
            .map(|(key, value)| KeyValue {
                key: Bytes::from((*key).to_owned()),
                value: Some(AnyValue {
                    value: Some(match value {
                        Json::String(text) => Value::StringValue(Bytes::from(text.clone())),
                        Json::Number(n) => Value::IntValue(n.as_i64().unwrap()),
                        Json::Bool(b) => Value::BoolValue(*b),
                        _ => panic!("test values are scalars"),
                    }),
                }),
            })
            .collect();
        Attributes::new(&pairs)
    }

    #[test]
    fn openinference_values_follow_their_mime_type() {
        let attrs = attributes(&[
            ("input.value", json!(r#"{"question": "hi"}"#)),
            ("input.mime_type", json!("application/json")),
            ("output.value", json!(r#"{"not": "parsed"}"#)),
            ("llm.input_messages.0.message.role", json!("user")),
        ]);
        assert_eq!(inputs(&attrs, &[], false), Some(json!({"question": "hi"})));
        assert_eq!(
            outputs(&attrs, &[], false),
            Some(json!({"output": r#"{"not": "parsed"}"#}))
        );
    }

    #[test]
    fn gen_ai_messages_keep_their_system_instructions() {
        let attrs = attributes(&[
            (
                "gen_ai.input.messages",
                json!(r#"[{"role":"user","parts":[{"type":"text","content":"hi"}]}]"#),
            ),
            (
                "gen_ai.system_instructions",
                json!(r#"[{"type":"text","content":"be brief"}]"#),
            ),
            (
                "gen_ai.output.messages",
                json!(r#"[{"role":"assistant","parts":[],"finish_reason":"stop"}]"#),
            ),
        ]);
        assert_eq!(
            inputs(&attrs, &[], false),
            Some(json!({
                "messages": [{"role": "user", "parts": [{"type": "text", "content": "hi"}]}],
                "system": [{"type": "text", "content": "be brief"}],
            }))
        );
        assert_eq!(
            outputs(&attrs, &[], false).unwrap()["messages"][0]["finish_reason"],
            "stop"
        );
    }

    #[test]
    fn indexed_messages_are_unflattened() {
        let attrs = attributes(&[
            ("llm.input_messages.1.message.role", json!("user")),
            (
                "llm.input_messages.1.message.contents.0.message_content.type",
                json!("text"),
            ),
            (
                "llm.input_messages.1.message.contents.0.message_content.text",
                json!("hi"),
            ),
            ("llm.input_messages.0.message.role", json!("system")),
            ("llm.input_messages.0.message.content", json!("be brief")),
            ("llm.output_messages.0.message.role", json!("assistant")),
            (
                "llm.output_messages.0.message.tool_calls.0.tool_call.function.name",
                json!("lookup"),
            ),
            (
                "llm.output_messages.0.message.tool_calls.0.tool_call.function.arguments",
                json!(r#"{"q":1}"#),
            ),
            ("llm.input_messages.x.message.role", json!("ignored")),
        ]);
        assert_eq!(
            inputs(&attrs, &[], false),
            Some(json!({"messages": [
                {"role": "system", "content": "be brief"},
                {"role": "user", "contents": [{"type": "text", "text": "hi"}]},
            ]}))
        );
        assert_eq!(
            outputs(&attrs, &[], false),
            Some(json!({"messages": [{"role": "assistant", "tool_calls": [
                {"function": {"name": "lookup", "arguments": r#"{"q":1}"#}},
            ]}]}))
        );

        // Traceloop's flattened prompts; `gen_ai.prompt.name` is not one.
        let attrs = attributes(&[
            ("gen_ai.prompt.name", json!("template")),
            ("gen_ai.prompt.10.role", json!("user")),
            ("gen_ai.prompt.10.content", json!("second")),
            ("gen_ai.prompt.2.role", json!("user")),
            ("gen_ai.prompt.2.content", json!("first")),
            ("gen_ai.completion.0.role", json!("assistant")),
            ("gen_ai.completion.0.finish_reason", json!("stop")),
        ]);
        assert_eq!(
            inputs(&attrs, &[], false),
            Some(json!({"messages": [
                {"role": "user", "content": "first"},
                {"role": "user", "content": "second"},
            ]}))
        );
        assert_eq!(
            outputs(&attrs, &[], false),
            Some(json!({"messages": [{"role": "assistant", "finish_reason": "stop"}]}))
        );
    }

    #[test]
    fn deep_indexed_names_stay_bounded() {
        let name = format!("gen_ai.prompt.0.{}", "a.".repeat(10_000) + "z");
        let attrs = attributes(&[(name.as_str(), json!("deep"))]);
        let value = inputs(&attrs, &[], false).unwrap();
        let mut depth = 0;
        let mut node = &value["messages"][0];
        while let Json::Object(object) = node {
            depth += 1;
            node = object.values().next().unwrap();
        }
        assert_eq!(depth, MAX_PATH_SEGMENTS);
        assert_eq!(node, &json!("deep"));
    }

    #[test]
    fn single_values_become_objects() {
        let attrs = attributes(&[
            ("gen_ai.prompt", json!(r#"{"question":"hi"}"#)),
            ("gen_ai.completion", json!("plain text")),
        ]);
        assert_eq!(inputs(&attrs, &[], false), Some(json!({"question": "hi"})));
        assert_eq!(
            outputs(&attrs, &[], false),
            Some(json!({"output": "plain text"}))
        );

        let attrs = attributes(&[
            (
                "langfuse.observation.input",
                json!(r#"[{"role": "user", "content": "hi"}]"#),
            ),
            ("langfuse.observation.output", json!(r#""ok""#)),
            ("langfuse.trace.input", json!("root only")),
            ("traceloop.entity.input", json!("[1, 2]")),
        ]);
        assert_eq!(
            inputs(&attrs, &[], false),
            Some(json!({"messages": [{"role": "user", "content": "hi"}]}))
        );
        assert_eq!(outputs(&attrs, &[], false), Some(json!({"output": "ok"})));
        let attrs = attributes(&[
            ("langfuse.trace.input", json!("root only")),
            ("traceloop.entity.input", json!("[1, 2]")),
            ("gen_ai.retrieval.query.text", json!("q")),
        ]);
        assert_eq!(
            inputs(&attrs, &[], true),
            Some(json!({"input": "root only"}))
        );
        assert_eq!(inputs(&attrs, &[], false), Some(json!({"input": [1, 2]})));
        let attrs = attributes(&[("gen_ai.retrieval.query.text", json!("q"))]);
        assert_eq!(inputs(&attrs, &[], false), Some(json!({"query": "q"})));
        assert_eq!(
            inputs(&attributes(&[("input.value", json!(""))]), &[], false),
            None
        );
    }

    #[test]
    fn retrieval_documents_are_outputs() {
        let attrs = attributes(&[
            ("retrieval.documents.0.document.id", json!("d1")),
            ("retrieval.documents.0.document.content", json!("text")),
            ("retrieval.documents.1.document.id", json!("d2")),
        ]);
        assert_eq!(
            outputs(&attrs, &[], false),
            Some(json!({"documents": [{"id": "d1", "content": "text"}, {"id": "d2"}]}))
        );
        let attrs = attributes(&[("gen_ai.retrieval.documents", json!(r#"[{"id": "d"}]"#))]);
        assert_eq!(
            outputs(&attrs, &[], false),
            Some(json!({"output": [{"id": "d"}]}))
        );
    }

    #[test]
    fn older_conventions_come_from_span_events() {
        let user = attributes(&[("content", json!("hi")), ("gen_ai.system", json!("openai"))]);
        let system = attributes(&[("content", json!("be brief"))]);
        let choice = attributes(&[
            ("index", json!(0)),
            ("finish_reason", json!("stop")),
            ("message", json!(r#"{"content": "ok"}"#)),
        ]);
        let events = [
            EventView {
                name: "gen_ai.system.message",
                attributes: &system,
            },
            EventView {
                name: "gen_ai.user.message",
                attributes: &user,
            },
            EventView {
                name: "gen_ai.choice",
                attributes: &choice,
            },
        ];
        let none = Attributes::default();
        assert_eq!(
            inputs(&none, &events, false),
            Some(json!({"messages": [
                {"role": "system", "content": "be brief"},
                {"role": "user", "content": "hi"},
            ]}))
        );
        assert_eq!(
            outputs(&none, &events, false),
            Some(json!({"messages": [
                {"role": "assistant", "content": "ok", "index": 0, "finish_reason": "stop"},
            ]}))
        );

        let prompt = attributes(&[("gen_ai.prompt", json!(r#"[{"role":"user","content":"x"}]"#))]);
        let details = attributes(&[(
            "gen_ai.output.messages",
            json!(r#"[{"role":"assistant","parts":[]}]"#),
        )]);
        let events = [
            EventView {
                name: "gen_ai.content.prompt",
                attributes: &prompt,
            },
            EventView {
                name: "gen_ai.client.inference.operation.details",
                attributes: &details,
            },
        ];
        assert_eq!(
            inputs(&none, &events, false),
            Some(json!({"messages": [{"role": "user", "content": "x"}]}))
        );
        assert_eq!(
            outputs(&none, &events, false),
            Some(json!({"messages": [{"role": "assistant", "parts": []}]}))
        );
        assert_eq!(inputs(&none, &[], false), None);
    }

    #[test]
    fn assistant_and_tool_message_events_keep_their_roles() {
        let assistant = attributes(&[("content", json!("calling"))]);
        let tool = attributes(&[("content", json!("done")), ("id", json!("call-1"))]);
        let events = [
            EventView {
                name: "gen_ai.assistant.message",
                attributes: &assistant,
            },
            EventView {
                name: "gen_ai.tool.message",
                attributes: &tool,
            },
        ];
        assert_eq!(
            inputs(&Attributes::default(), &events, false),
            Some(json!({"messages": [
                {"role": "assistant", "content": "calling"},
                {"role": "tool", "content": "done", "id": "call-1"},
            ]}))
        );
    }

    #[test]
    fn unwrapped_openinference_messages_stay_as_sent() {
        let attrs = attributes(&[
            ("llm.input_messages.0.role", json!("user")),
            ("llm.input_messages.0.message", json!("not a wrapper")),
            (
                "llm.input_messages.0.tool_calls.0.function.name",
                json!("f"),
            ),
        ]);
        assert_eq!(
            inputs(&attrs, &[], false),
            Some(json!({"messages": [{
                "role": "user",
                "message": "not a wrapper",
                "tool_calls": [{"function": {"name": "f"}}],
            }]}))
        );
    }
}
