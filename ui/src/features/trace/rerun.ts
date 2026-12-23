/**
 * A recorded model call as a chat completion that can be sent again. The step may come from
 * any SDK, so its messages are put into the one shape every OpenAI-compatible provider takes,
 * and what has no place there is named, not dropped in silence. docs/ui.md section 7.4.
 */
import type { JsonNode } from "../../api/json-lossless.ts";
import {
  CALL_KINDS,
  type RawMessage,
  type ToolCall,
  compactJson,
  contentOf,
  contentText,
  conversationOf,
  member,
  rawCallsOf,
  readable,
  textOf,
  toolCallOf,
} from "./readable.ts";

export type ChatMessage = {
  role: string;
  text: string;
  toolCalls: (ToolCall & { id: string })[];
  /** The call a tool message answers. */
  answers: string | null;
};

export type Chat = {
  messages: ChatMessage[];
  /** Everything of the request but its messages and model, ready to send. */
  settings: Record<string, unknown>;
  toolCount: number;
  /** What the step had and this cannot send, in the step's own words. */
  leftOut: string[];
};

const RESULT_KINDS: unknown[] = ["tool_result", "tool_call_response"];
/** A model's notes to itself. A provider takes back none but its own, so they go unsaid. */
const THOUGHT_KINDS: unknown[] = ["thinking", "redacted_thinking", "reasoning"];

/** The settings of a chat completion that change its answer. */
const SETTINGS = [
  "temperature",
  "top_p",
  "max_tokens",
  "max_completion_tokens",
  "stop",
  "seed",
  "frequency_penalty",
  "presence_penalty",
  "reasoning_effort",
  "response_format",
  "tool_choice",
  "parallel_tool_calls",
];
/** Settings of other APIs, which a chat completion has no name for. */
const FOREIGN_SETTINGS = [
  "stop_sequences",
  "top_k",
  "thinking",
  "output_config",
  "max_output_tokens",
  "reasoning",
  "text",
  "previous_response_id",
];

const kindOf = (node: JsonNode) => textOf(member(node, "type"));

const isText = (node: JsonNode) =>
  textOf(node) !== null ||
  textOf(member(node, "text")) !== null ||
  (kindOf(node) === "text" && textOf(member(node, "content")) !== null);

const spoken = (text: string): JsonNode => ({
  type: "object",
  entries: [["content", { type: "string", value: text }]],
});

const plain = (node: JsonNode): unknown => JSON.parse(compactJson(node));

/** A message as one or more of a chat completion's, and the kinds of content left out of it. */
function chatMessagesOf({ role, body }: RawMessage): { messages: ChatMessage[]; other: string[] } {
  const content = contentOf(body);
  const blocks = content?.type === "array" ? content.items : [];
  const results = blocks.filter((block) => RESULT_KINDS.includes(kindOf(block)));
  const text =
    content?.type === "array"
      ? contentText({ type: "array", items: blocks.filter(isText) })
      : contentText(content);
  const other = blocks
    .filter((block) => !isText(block))
    .map((block) => kindOf(block) ?? "content")
    .filter((kind) => ![...CALL_KINDS, ...RESULT_KINDS, ...THOUGHT_KINDS].includes(kind));
  const answered = results.map((result): ChatMessage => ({
    role: "tool",
    text: contentText({ type: "array", items: [result] }),
    toolCalls: [],
    answers: textOf(member(result, "tool_use_id") ?? member(result, "id")),
  }));
  const toolCalls = rawCallsOf(body).flatMap((call) => {
    const read = toolCallOf(call);
    return read ? [{ ...read, id: textOf(member(call, "id")) ?? "" }] : [];
  });
  // Anthropic answers a tool inside the user's message; a chat completion does it apart.
  const own: ChatMessage[] =
    results.length > 0 && text === "" && toolCalls.length === 0
      ? []
      : [{ role, text, toolCalls, answers: textOf(member(body, "tool_call_id")) }];
  return { messages: [...answered, ...own], other };
}

/** Calls made at once are one message here; the Responses API lists each on its own. */
function withCallsTogether(messages: ChatMessage[]): ChatMessage[] {
  const together: ChatMessage[] = [];
  for (const message of messages) {
    const last = together.at(-1);
    if (message.toolCalls.length > 0 && message.text === "" && last?.role === "assistant") {
      together[together.length - 1] = {
        ...last,
        toolCalls: [...last.toolCalls, ...message.toolCalls],
      };
    } else {
      together.push(message);
    }
  }
  return together;
}

/**
 * Pairs every tool message with its call. A provider refuses a conversation where one is
 * missing: calls recorded without an id get one, a result without one takes the next call
 * still open, and a result that answers no call is told as the user's words.
 */
function pairCalls(messages: ChatMessage[]): ChatMessage[] {
  let made = 0;
  const open: string[] = [];
  return withCallsTogether(messages).map((message) => {
    if (message.role === "tool") {
      const at = message.answers === null ? 0 : open.indexOf(message.answers);
      const [answers] = at === -1 ? [] : open.splice(at, 1);
      return answers === undefined
        ? { ...message, role: "user", answers: null }
        : { ...message, answers };
    }
    const toolCalls = message.toolCalls.map((call) => {
      made += 1;
      return call.id === "" ? { ...call, id: `call_${made}` } : call;
    });
    open.push(...toolCalls.map((call) => call.id));
    return {
      ...message,
      // OpenAI's newer name for the system prompt, which other providers do not know.
      role: message.role === "developer" ? "system" : message.role,
      toolCalls,
      answers: null,
    };
  });
}

/** A tool's definition for a chat completion: as it is, or put into that shape. */
function toolOf(node: JsonNode): unknown {
  if (kindOf(node) === "function" && member(node, "function")?.type === "object") {
    return plain(node);
  }
  const name = textOf(member(node, "name"));
  const parameters = member(node, "input_schema") ?? member(node, "parameters");
  const description = textOf(member(node, "description"));
  return name === null || parameters === undefined
    ? null
    : {
        type: "function",
        function: {
          name,
          ...(description === null ? {} : { description }),
          parameters: plain(parameters),
        },
      };
}

/** Whether a setting has the value a chat completion gives it: Anthropic shares some names. */
const fits = (name: string, value: JsonNode) =>
  name !== "tool_choice" || value.type === "string" || kindOf(value) === "function";

/**
 * The call a step recorded, or null when its input is no conversation. LangChain records
 * the settings apart from the input, under `extra.invocation_params`.
 */
export function chatOf(input: JsonNode, extra?: JsonNode): Chat | null {
  const text = readable(input);
  const raw =
    conversationOf(input) ??
    (text.kind === "text" ? [{ role: "user", body: spoken(text.text) }] : null);
  if (raw === null) {
    return null;
  }
  const read = raw.map(chatMessagesOf);
  const leftOut = new Set(read.flatMap((message) => message.other));
  const params = member(extra, "invocation_params");
  const setting = (name: string) => {
    const value = member(input, name) ?? member(params, name);
    return value === undefined || value.type === "null" ? undefined : value;
  };
  const settings: Record<string, unknown> = {};
  for (const name of SETTINGS) {
    const value = setting(name);
    if (value !== undefined && fits(name, value)) {
      settings[name] = plain(value);
    } else if (value !== undefined) {
      leftOut.add(name);
    }
  }
  for (const name of FOREIGN_SETTINGS) {
    if (setting(name) !== undefined) {
      leftOut.add(name);
    }
  }
  const listed = setting("tools");
  const tools = listed?.type === "array" ? listed.items : [];
  const sent = tools.map(toolOf).filter((tool) => tool !== null);
  if (sent.length > 0) {
    settings.tools = sent;
  } else {
    // A choice among no tools is refused.
    delete settings.tool_choice;
    delete settings.parallel_tool_calls;
  }
  for (const tool of tools) {
    if (toolOf(tool) === null) {
      leftOut.add(textOf(member(tool, "name")) ?? kindOf(tool) ?? "a tool");
    }
  }
  return {
    messages: pairCalls(read.flatMap((message) => message.messages)),
    settings,
    toolCount: sent.length,
    leftOut: [...leftOut],
  };
}

/** The messages as a chat completion takes them. */
export function requestMessages(messages: readonly ChatMessage[]) {
  return messages.map(({ role, text, toolCalls, answers }) => ({
    role,
    // A message that only calls tools says nothing, and some providers refuse an empty text.
    content: text === "" && toolCalls.length > 0 ? null : text,
    ...(toolCalls.length > 0
      ? {
          tool_calls: toolCalls.map(({ id, name, args }) => ({
            id,
            type: "function",
            function: { name, arguments: args === "" ? "{}" : args },
          })),
        }
      : {}),
    ...(answers === null ? {} : { tool_call_id: answers }),
  }));
}
