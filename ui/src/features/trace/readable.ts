/**
 * What a payload says, for a reader: the messages of a conversation, or the one text that
 * matters. Shapes come from whoever sent them, so everything here is a guess that gives way
 * to the JSON itself, which stays one press away. docs/ui.md section 7.4.
 */
import { type JsonNode, parseJson } from "../../api/json-lossless.ts";

export type ToolCall = { name: string; args: string };
export type Message = { role: string; text: string; toolCalls: ToolCall[] };
export type Readable =
  { kind: "messages"; messages: Message[] } | { kind: "text"; text: string } | { kind: "none" };

/** A key that spells what the step was given or gave back, the likelier first. */
const TEXT_KEYS = [
  "output",
  "answer",
  "question",
  "query",
  "input",
  "result",
  "response",
  "content",
  "text",
  "completion",
  "prompt",
];
/** Every spelling of a role, and the word shown for it. */
const ROLES = new Map([
  ["user", "user"],
  ["human", "user"],
  ["humanmessage", "user"],
  ["humanmessagechunk", "user"],
  ["assistant", "assistant"],
  ["ai", "assistant"],
  ["aimessage", "assistant"],
  ["aimessagechunk", "assistant"],
  ["model", "assistant"],
  ["system", "system"],
  ["developer", "developer"],
  ["systemmessage", "system"],
  ["tool", "tool"],
  ["toolmessage", "tool"],
  ["function", "tool"],
  ["functionmessage", "tool"],
]);

export function member(node: JsonNode | undefined, key: string): JsonNode | undefined {
  return node?.type === "object" ? node.entries.find(([name]) => name === key)?.[1] : undefined;
}

export const textOf = (node: JsonNode | undefined): string | null =>
  node?.type === "string" ? node.value : null;

/** One line of JSON, with every number as it was sent (ADR 0024). */
export function compactJson(node: JsonNode): string {
  switch (node.type) {
    case "null":
      return "null";
    case "boolean":
      return String(node.value);
    case "number":
      return node.raw;
    case "string":
      return JSON.stringify(node.value);
    case "array":
      return `[${node.items.map(compactJson).join(", ")}]`;
    case "object":
      return `{${node.entries.map(([key, value]) => `${JSON.stringify(key)}: ${compactJson(value)}`).join(", ")}}`;
  }
}

/** What a message holds: OpenInference lists `contents`, and OpenTelemetry's GenAI `parts`. */
export const contentOf = (message: JsonNode): JsonNode | undefined =>
  member(message, "content") ?? member(message, "contents") ?? member(message, "parts");

export const CALL_KINDS: unknown[] = ["tool_use", "tool_call"];

/** The text of a message's content: a string, or the text blocks of a list. */
export function contentText(node: JsonNode | undefined): string {
  if (node === undefined || node.type === "null") {
    return "";
  }
  if (node.type === "string") {
    return node.value;
  }
  if (node.type === "array") {
    return node.items
      .map((item) => {
        const kind = textOf(member(item, "type"));
        const text =
          textOf(item) ??
          textOf(member(item, "text")) ??
          (kind === "text" ? textOf(member(item, "content")) : null);
        return (
          text ??
          (CALL_KINDS.includes(kind)
            ? null
            : kind === "tool_result" || kind === "tool_call_response"
              ? contentText(
                  member(item, "content") ?? member(item, "response") ?? member(item, "result"),
                )
              : `[${kind ?? "content"}]`)
        );
      })
      .filter((text) => text !== null)
      .join("\n");
  }
  return compactJson(node);
}

function argsText(node: JsonNode | undefined): string {
  return node === undefined ? "" : (textOf(node) ?? compactJson(node));
}

/** The tool calls of a message as they were sent: listed beside its content, or in it. */
export function rawCallsOf(message: JsonNode): JsonNode[] {
  const listed =
    member(message, "tool_calls") ?? member(member(message, "additional_kwargs"), "tool_calls");
  if (listed?.type === "array" && listed.items.length > 0) {
    return listed.items;
  }
  const content = contentOf(message);
  return content?.type === "array"
    ? content.items.filter((item) => CALL_KINDS.includes(textOf(member(item, "type"))))
    : [];
}

/** The name and arguments of a call, or null when it names no tool. */
export function toolCallOf(call: JsonNode): ToolCall | null {
  const target = member(call, "function") ?? call;
  const name = textOf(member(target, "name"));
  return name === null
    ? null
    : {
        name,
        args: argsText(
          member(target, "arguments") ?? member(target, "args") ?? member(target, "input"),
        ),
      };
}

const toolCallsOf = (message: JsonNode): ToolCall[] =>
  rawCallsOf(message)
    .map(toolCallOf)
    .filter((call) => call !== null);

/** A message as it was sent, out of the wrapping its SDK put around it. */
export type RawMessage = { role: string; body: JsonNode };

/** An item of OpenAI's Responses API, where a tool call and its result stand on their own. */
function responseItemOf(node: JsonNode): RawMessage | null {
  const kind = textOf(member(node, "type"));
  const callId = member(node, "call_id");
  const id: [string, JsonNode][] = callId === undefined ? [] : [["id", callId]];
  if (kind === "function_call" && node.type === "object") {
    const rest = node.entries.filter(([key]) => key !== "id");
    const call: JsonNode = { type: "object", entries: [...id, ...rest] };
    const calls: JsonNode = { type: "array", items: [call] };
    return { role: "assistant", body: { type: "object", entries: [["tool_calls", calls]] } };
  }
  const output = member(node, "output");
  return kind === "function_call_output" && output !== undefined
    ? {
        role: "tool",
        body: {
          type: "object",
          entries: [["content", output], ...(callId ? [["tool_call_id", callId] as const] : [])],
        } as JsonNode,
      }
    : null;
}

/** One chat message in any of the shapes the SDKs send, or null when it is something else. */
function rawMessageOf(node: JsonNode): RawMessage | null {
  const item = responseItemOf(node);
  if (item !== null) {
    return item;
  }
  if (node.type === "array") {
    const [role, content] = node.items;
    const known = ROLES.get(textOf(role)?.toLowerCase() ?? "");
    return node.items.length === 2 && known !== undefined && content !== undefined
      ? { role: known, body: { type: "object", entries: [["content", content]] } }
      : null;
  }
  const kwargs = member(node, "kwargs");
  const path = member(node, "id");
  const data = member(node, "data");
  // LangChain's serialized form names its class; its dict form nests `data` under `type`.
  const body =
    kwargs !== undefined && path?.type === "array"
      ? kwargs
      : data?.type === "object" && member(data, "content")
        ? data
        : node;
  const className = path?.type === "array" ? textOf(path.items.at(-1)) : null;
  const said = textOf(member(node, "role")) ?? className ?? textOf(member(node, "type"));
  if (said === null || (contentOf(body) === undefined && toolCallsOf(body).length === 0)) {
    return null;
  }
  const role = said.toLowerCase();
  return { role: ROLES.get(role) ?? role, body };
}

function messagesOf(node: JsonNode | undefined): RawMessage[] | null {
  if (node?.type !== "array" || node.items.length === 0) {
    return null;
  }
  // What a model thought before it spoke is an item of its own in the Responses API.
  const said = node.items.filter((item) => textOf(member(item, "type")) !== "reasoning");
  const messages = said.map(rawMessageOf);
  if (messages.length > 0 && messages.every((message) => message !== null)) {
    return messages;
  }
  // A batch of conversations, as LangChain sends its model calls: one is the usual case.
  const [only] = node.items;
  return node.items.length === 1 && only?.type === "array" ? messagesOf(only) : null;
}

/** The Responses API also takes one text as its input, beside the model it is for. */
function askedOf(node: JsonNode): RawMessage[] | null {
  const input = member(node, "input");
  return input?.type === "string" && (member(node, "model") ?? member(node, "instructions"))
    ? [{ role: "user", body: { type: "object", entries: [["content", input]] } }]
    : null;
}

/** The messages in a step's input or output, if that is what it holds. */
export function conversationOf(node: JsonNode): RawMessage[] | null {
  const listed =
    messagesOf(node) ??
    messagesOf(member(node, "messages")) ??
    messagesOf(member(node, "input")) ??
    askedOf(node);
  if (listed) {
    // Anthropic keeps the system prompt beside its messages, and so does the Responses API.
    const system = member(node, "system") ?? member(node, "instructions");
    return system === undefined || contentText(system) === ""
      ? listed
      : [{ role: "system", body: { type: "object", entries: [["content", system]] } }, ...listed];
  }
  const alone =
    node.type === "object"
      ? (rawMessageOf(node) ?? rawMessageOf(member(node, "message") ?? node))
      : null;
  if (alone) {
    return [alone];
  }
  const choices = member(node, "choices");
  if (choices?.type === "array") {
    return messagesOf({
      type: "array",
      items: choices.items.map((choice) => member(choice, "message") ?? choice),
    });
  }
  let generations = member(node, "generations");
  while (generations?.type === "array" && generations.items[0]?.type === "array") {
    generations = generations.items[0];
  }
  if (generations?.type === "array" && generations.items.length > 0) {
    return messagesOf({
      type: "array",
      items: generations.items.map((item) => member(item, "message") ?? item),
    });
  }
  const output = member(node, "output");
  return output === undefined ? null : (messagesOf(output) ?? asList(rawMessageOf(output)));
}

const asList = (message: RawMessage | null): RawMessage[] | null => (message ? [message] : null);

const messageOf = ({ role, body }: RawMessage): Message => ({
  role,
  text: contentText(contentOf(body)),
  toolCalls: toolCallsOf(body),
});

/** How a payload reads, or "none" when only its JSON does. */
export function readable(node: JsonNode): Readable {
  if (node.type === "string") {
    return { kind: "text", text: node.value };
  }
  if (node.type !== "object" && node.type !== "array") {
    return { kind: "none" };
  }
  const messages = conversationOf(node);
  if (messages) {
    return { kind: "messages", messages: messages.map(messageOf) };
  }
  // One text under one name says it all; more than one is a record, which JSON shows better.
  const only = node.type === "object" && node.entries.length === 1 ? node.entries[0] : undefined;
  const text = only === undefined ? null : textOf(only[1]);
  return text === null ? { kind: "none" } : { kind: "text", text };
}

const oneLine = (text: string) => text.replace(/\s+/g, " ").trim();

/** The one line a flow card shows: the last thing said, a tool call, or the likeliest text. */
export function gist(node: JsonNode): string {
  const read = readable(node);
  if (read.kind === "text") {
    return oneLine(read.text);
  }
  if (read.kind === "messages") {
    const last = read.messages.at(-1) as Message;
    const calls = last.toolCalls.map((call) => `calls ${call.name}(${call.args})`).join(", ");
    return oneLine([last.text, calls].filter((part) => part !== "").join(" ")) || "(empty message)";
  }
  for (const key of TEXT_KEYS) {
    const text = textOf(member(node, key));
    if (text !== null && text.trim() !== "") {
      return oneLine(text);
    }
  }
  const only = node.type === "object" && node.entries.length === 1 ? node.entries[0] : undefined;
  if (only && only[1].type === "object") {
    return gist(only[1]);
  }
  return oneLine(compactJson(node));
}

/**
 * JSON cut at any place, closed where it was cut: a preview holds only the start of a
 * value. Null when what is there is not the start of JSON.
 */
export function closeJson(cut: string): string | null {
  const closers: string[] = [];
  let inString = false;
  let escaped = false;
  for (const char of cut) {
    if (inString) {
      if (escaped) {
        escaped = false;
      } else if (char === "\\") {
        escaped = true;
      } else if (char === '"') {
        inString = false;
      }
    } else if (char === '"') {
      inString = true;
    } else if (char === "{" || char === "[") {
      closers.push(char === "{" ? "}" : "]");
    } else if (char === "}" || char === "]") {
      if (closers.pop() !== char) {
        return null;
      }
    }
  }
  let text = cut;
  if (inString) {
    // An escape cut in half goes: `\`, `\u`, `\u00`.
    text = `${text.replace(/\\(?:u[0-9a-fA-F]{0,3})?$/, (tail) => (escaped || tail.length > 1 ? "" : tail))}"`;
  }
  const end = closers.reverse().join("");
  // What the cut left hanging: a comma, a key without its value, half a literal or number.
  const attempts = [
    text,
    text.replace(/,\s*$/, ""),
    `${text.replace(/\s+$/, "")}${/:\s*$/.test(text) ? "null" : ":null"}`,
    text.replace(/[^\s,:[{]*$/, "null"),
  ];
  for (const attempt of attempts) {
    try {
      const whole = attempt + end;
      JSON.parse(whole);
      return whole;
    } catch {
      // The next one.
    }
  }
  return null;
}

/** The gist of a preview, which can stop anywhere. Null when there is nothing to say. */
export function previewGist(preview: string | null | undefined): string | null {
  if (preview === null || preview === undefined || preview === "") {
    return null;
  }
  const whole = closeJson(preview);
  if (whole === null) {
    return oneLine(preview);
  }
  const node = parseJson(whole);
  const empty =
    node.type === "null" ||
    (node.type === "object" && node.entries.length === 0) ||
    (node.type === "array" && node.items.length === 0);
  return empty ? null : gist(node) || "(empty)";
}
