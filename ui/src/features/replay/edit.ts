/**
 * What a reader can change in a step's input or output: the texts in it, each on its own, or
 * the JSON itself. Everything else goes back exactly as it was recorded, because the agent's
 * code gets it. docs/ui.md section 7.4.
 */
import { type JsonNode, parseJson } from "../../api/json-lossless.ts";
import type { DecodedRun } from "../../workers/decoders.ts";
import { compactJson, member, textOf } from "../trace/readable.ts";

type Path = (string | number)[];
/** One text of a payload, and where it is. */
export type EditableText = { path: Path; label: string; text: string };
export type Side = "inputs" | "outputs";

/** The texts of a message: what it says, and what it calls its tools with. */
function textsOfMessage(message: JsonNode, path: Path): EditableText[] {
  const role = textOf(member(message, "role")) ?? "message";
  const content = member(message, "content");
  const said: EditableText[] =
    content?.type === "string"
      ? [{ path: [...path, "content"], label: role, text: content.value }]
      : content?.type === "array"
        ? content.items.flatMap((part, index) => {
            const text = textOf(member(part, "text"));
            return text === null
              ? []
              : [{ path: [...path, "content", index, "text"], label: role, text }];
          })
        : [];
  const calls = member(message, "tool_calls");
  const called = (calls?.type === "array" ? calls.items : []).flatMap((call, index) => {
    const name = textOf(member(member(call, "function"), "name"));
    const text = textOf(member(member(call, "function"), "arguments"));
    return name === null || text === null
      ? []
      : [
          {
            path: [...path, "tool_calls", index, "function", "arguments"],
            label: `${role} calls ${name}`,
            text,
          },
        ];
  });
  // Beside a call, an empty text is only how the provider says that nothing was said.
  return [...(called.length > 0 ? said.filter(({ text }) => text !== "") : said), ...called];
}

/** The texts to change in a payload, or none when only its JSON can be. */
export function textsOf(value: JsonNode): EditableText[] {
  const messages = member(value, "messages");
  if (messages?.type === "array") {
    return messages.items.flatMap((item, index) => textsOfMessage(item, ["messages", index]));
  }
  const choices = member(value, "choices");
  if (choices?.type === "array") {
    return choices.items.flatMap((choice, index) => {
      const message = member(choice, "message");
      return message ? textsOfMessage(message, ["choices", index, "message"]) : [];
    });
  }
  const only = value.type === "object" && value.entries.length === 1 ? value.entries[0] : undefined;
  const text = textOf(only?.[1]);
  return only && text !== null ? [{ path: [only[0]], label: only[0], text }] : [];
}

/** `value` with the text at `path` replaced, and nothing else touched. */
function withText(value: JsonNode, [step, ...rest]: Path, text: string): JsonNode {
  if (step === undefined) {
    return { type: "string", value: text };
  }
  if (value.type === "array") {
    return {
      type: "array",
      items: value.items.map((item, at) => (at === step ? withText(item, rest, text) : item)),
    };
  }
  return value.type === "object"
    ? {
        type: "object",
        entries: value.entries.map(([key, item]) =>
          key === step ? [key, withText(item, rest, text)] : [key, item],
        ),
      }
    : value;
}

export const withTexts = (value: JsonNode, texts: readonly EditableText[]): JsonNode =>
  texts.reduce((changed, { path, text }) => withText(changed, path, text), value);

/** Typed JSON to send as it is, or what is wrong with it. */
export function objectIn(text: string): { json: string } | { problem: string } {
  try {
    const value = parseJson(text);
    return value.type === "object"
      ? { json: compactJson(value) }
      : { problem: "This has to be a JSON object: names and values in braces." };
  } catch (error) {
    return { problem: error instanceof Error ? error.message : "This is not JSON." };
  }
}

/** Whether `orrery-replay` can run an agent from this step: the SDK says how it was traced. */
export const canReplay = (run: DecodedRun): boolean =>
  run.metadata.ls_method === "traceable" && Boolean(run.parent_run_id);

/**
 * Why another answer cannot be given to the agent, or null when it can. The helper refuses
 * the same steps; this says so before a replay is made.
 */
export function answerRefusal(
  run: DecodedRun,
  inputs: JsonNode | undefined,
  outputs: JsonNode | undefined,
): string | null {
  if (run.run_type !== "llm") {
    return null;
  }
  const streamed = member(inputs, "stream");
  if (streamed?.type === "boolean" && streamed.value) {
    return "The agent read this answer as a stream, which a replay cannot give back yet.";
  }
  if (run.name === "ChatAnthropic") {
    return "A replay cannot give back an answer of Anthropic's client yet.";
  }
  return textOf(member(outputs, "object")) === "response"
    ? "A replay cannot give back an answer of OpenAI's Responses API yet."
    : null;
}
