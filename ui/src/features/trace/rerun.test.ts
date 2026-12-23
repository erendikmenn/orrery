import { describe, expect, it } from "vitest";

import { parseJson } from "../../api/json-lossless.ts";
import { chatOf, requestMessages } from "./rerun.ts";

const node = (value: unknown) => parseJson(JSON.stringify(value));
const chat = (input: unknown, extra?: unknown) =>
  chatOf(node(input), extra === undefined ? undefined : node(extra));
const sent = (input: unknown) => requestMessages(chat(input)?.messages ?? []);

const search = (id: string, args = '{"q":"x"}') => ({
  id,
  type: "function",
  function: { name: "search", arguments: args },
});

describe("chatOf", () => {
  it("sends an OpenAI request again as it was", () => {
    const messages = [
      { role: "system", content: "Be brief" },
      { role: "user", content: "Why?" },
      { role: "assistant", content: null, tool_calls: [search("c1"), search("c2")] },
      { role: "tool", tool_call_id: "c2", content: "two" },
      { role: "tool", tool_call_id: "c1", content: "one" },
    ];
    expect(sent({ messages })).toEqual(messages);
  });

  it("puts Anthropic's prompt, calls and results in their places", () => {
    expect(
      sent({
        system: [{ type: "text", text: "Be brief" }],
        messages: [
          { role: "user", content: "Why?" },
          {
            role: "assistant",
            content: [
              { type: "thinking", thinking: "hm" },
              { type: "text", text: "Looking" },
              { type: "tool_use", id: "t1", name: "search", input: { q: "x" } },
            ],
          },
          {
            role: "user",
            content: [
              { type: "tool_result", tool_use_id: "t1", content: [{ type: "text", text: "3" }] },
              { type: "text", text: "And?" },
            ],
          },
        ],
      }),
    ).toEqual([
      { role: "system", content: "Be brief" },
      { role: "user", content: "Why?" },
      { role: "assistant", content: "Looking", tool_calls: [search("t1", '{"q": "x"}')] },
      { role: "tool", tool_call_id: "t1", content: "3" },
      { role: "user", content: "And?" },
    ]);
  });

  it("reads LangChain's batch and its settings, and gives a call without an id one", () => {
    const read = chat(
      {
        messages: [
          [
            { id: ["x", "HumanMessage"], kwargs: { content: "Why?" } },
            {
              id: ["x", "AIMessage"],
              kwargs: { content: "", tool_calls: [{ name: "search", args: { q: "x" } }] },
            },
            { id: ["x", "ToolMessage"], kwargs: { content: "3" } },
          ],
        ],
      },
      { invocation_params: { temperature: 0.2, model: "m", stop: null } },
    );
    expect(read?.settings).toEqual({ temperature: 0.2 });
    expect(requestMessages(read?.messages ?? [])).toEqual([
      { role: "user", content: "Why?" },
      { role: "assistant", content: null, tool_calls: [search("call_1", '{"q": "x"}')] },
      { role: "tool", tool_call_id: "call_1", content: "3" },
    ]);
  });

  it("reads the Responses API, where calls made at once are listed apart", () => {
    const call = (id: string) => ({
      type: "function_call",
      id: `item_${id}`,
      call_id: id,
      name: "search",
      arguments: '{"q":"x"}',
    });
    expect(
      sent({
        instructions: "Be brief",
        input: [
          { role: "user", content: [{ type: "input_text", text: "Why?" }] },
          { type: "reasoning", summary: [] },
          call("c1"),
          call("c2"),
          { type: "function_call_output", call_id: "c1", output: "one" },
          { type: "function_call_output", call_id: "c2", output: "two" },
        ],
      }),
    ).toEqual([
      { role: "system", content: "Be brief" },
      { role: "user", content: "Why?" },
      { role: "assistant", content: null, tool_calls: [search("c1"), search("c2")] },
      { role: "tool", tool_call_id: "c1", content: "one" },
      { role: "tool", tool_call_id: "c2", content: "two" },
    ]);
  });

  it("tells a result that answers no call as the user's words", () => {
    expect(sent({ messages: [{ role: "tool", tool_call_id: "gone", content: "3" }] })).toEqual([
      { role: "user", content: "3" },
    ]);
  });

  it("asks a plain text as the user, and leaves a record alone", () => {
    expect(sent({ prompt: "Why?" })).toEqual([{ role: "user", content: "Why?" }]);
    expect(sent("Why?")).toEqual([{ role: "user", content: "Why?" }]);
    expect(chat({ a: "1", b: "2" })).toBeNull();
    expect(chat([])).toBeNull();
  });

  it("keeps the settings and tools a chat completion has, and names the rest", () => {
    const messages = [{ role: "user", content: "Why?" }];
    const schema = { type: "object", properties: {} };
    const openai = chat({
      messages,
      temperature: 0,
      max_completion_tokens: 50,
      response_format: { type: "json_object" },
      tools: [{ type: "function", function: { name: "search", parameters: schema } }],
      tool_choice: "auto",
      stream: true,
    });
    expect(openai?.settings).toEqual({
      temperature: 0,
      max_completion_tokens: 50,
      response_format: { type: "json_object" },
      tools: [{ type: "function", function: { name: "search", parameters: schema } }],
      tool_choice: "auto",
    });
    expect(openai?.toolCount).toBe(1);
    expect(openai?.leftOut).toEqual([]);

    const anthropic = chat({
      messages: [{ role: "user", content: [{ type: "image" }, { type: "text", text: "Why?" }] }],
      max_tokens: 50,
      thinking: { type: "enabled" },
      tool_choice: { type: "auto" },
      tools: [
        { name: "search", description: "Looks", input_schema: schema },
        { type: "web_search_20260209", name: "web_search" },
      ],
    });
    expect(anthropic?.messages[0]?.text).toBe("Why?");
    expect(anthropic?.settings).toEqual({
      max_tokens: 50,
      tools: [
        {
          type: "function",
          function: { name: "search", description: "Looks", parameters: schema },
        },
      ],
    });
    expect(anthropic?.leftOut).toEqual(["image", "tool_choice", "thinking", "web_search"]);
  });

  it("sends no tool choice without a tool to choose", () => {
    const read = chat({
      messages: [{ role: "user", content: "Why?" }],
      tools: [],
      tool_choice: "auto",
      parallel_tool_calls: false,
    });
    expect(read?.settings).toEqual({});
  });
});
