import { describe, expect, it } from "vitest";

import { parseJson } from "../../api/json-lossless.ts";
import { closeJson, compactJson, previewGist, readable } from "./readable.ts";

const read = (value: unknown) => readable(parseJson(JSON.stringify(value)));

describe("readable", () => {
  it("reads the messages of an OpenAI request, system text included", () => {
    expect(
      read({
        model: "m",
        system: "Be brief",
        messages: [
          { role: "user", content: [{ type: "text", text: "Hi" }, { type: "image_url" }] },
          {
            role: "assistant",
            content: null,
            tool_calls: [{ function: { name: "search", arguments: '{"q":"x"}' } }],
          },
        ],
      }),
    ).toEqual({
      kind: "messages",
      messages: [
        { role: "system", text: "Be brief", toolCalls: [] },
        { role: "user", text: "Hi\n[image_url]", toolCalls: [] },
        { role: "assistant", text: "", toolCalls: [{ name: "search", args: '{"q":"x"}' }] },
      ],
    });
  });

  it("reads an OpenAI answer, an Anthropic answer and LangChain's shapes", () => {
    const answer = { kind: "messages", messages: [{ role: "assistant", text: "Yes" }] };
    for (const value of [
      { choices: [{ message: { role: "assistant", content: "Yes" } }], usage: {} },
      { role: "assistant", content: [{ type: "text", text: "Yes" }] },
      { generations: [[{ message: { id: ["x", "AIMessage"], kwargs: { content: "Yes" } } }]] },
      { output: { type: "ai", content: "Yes" } },
      { messages: [{ type: "ai", data: { content: "Yes" } }] },
      { messages: [[{ type: "ai", content: "Yes" }]] },
      { messages: [["ai", "Yes"]] },
    ]) {
      expect(read(value)).toMatchObject(answer);
    }
  });

  it("reads Anthropic's tool use as a call and its result as text", () => {
    expect(
      read({
        messages: [
          { role: "assistant", content: [{ type: "tool_use", name: "get", input: { id: 1 } }] },
          { role: "user", content: [{ type: "tool_result", content: "found" }] },
        ],
      }),
    ).toEqual({
      kind: "messages",
      messages: [
        { role: "assistant", text: "", toolCalls: [{ name: "get", args: '{"id": 1}' }] },
        { role: "user", text: "found", toolCalls: [] },
      ],
    });
  });

  it("reads a pair of role and text, whatever the SDK calls the role", () => {
    expect(
      read({
        messages: [
          ["user", "Hi"],
          ["ai", "Yes"],
        ],
      }),
    ).toMatchObject({
      messages: [
        { role: "user", text: "Hi" },
        { role: "assistant", text: "Yes" },
      ],
    });
  });

  it("keeps a role that names something every object has as the word it is", () => {
    for (const role of ["constructor", "__proto__", "toString"]) {
      expect(read({ role, content: "x" })).toEqual({
        kind: "messages",
        messages: [{ role: role.toLowerCase(), text: "x", toolCalls: [] }],
      });
      expect(read([[role, "x"]])).toEqual({ kind: "none" });
    }
  });

  it("reads what OpenTelemetry and OpenInference spans are stored as", () => {
    expect(
      read({
        system: [{ type: "text", content: "Be brief" }],
        messages: [
          { role: "user", parts: [{ type: "text", content: "Hi" }] },
          { role: "assistant", parts: [{ type: "tool_call", name: "get", arguments: { id: 1 } }] },
          { role: "tool", parts: [{ type: "tool_call_response", response: "found" }] },
        ],
      }),
    ).toEqual({
      kind: "messages",
      messages: [
        { role: "system", text: "Be brief", toolCalls: [] },
        { role: "user", text: "Hi", toolCalls: [] },
        { role: "assistant", text: "", toolCalls: [{ name: "get", args: '{"id": 1}' }] },
        { role: "tool", text: "found", toolCalls: [] },
      ],
    });
    expect(
      read({ messages: [{ role: "user", contents: [{ type: "text", text: "Hi" }] }] }),
    ).toMatchObject({ messages: [{ role: "user", text: "Hi" }] });
  });

  it("reads one text under one name, and leaves a record to its JSON", () => {
    expect(read({ question: "Why?" })).toEqual({ kind: "text", text: "Why?" });
    expect(read("Why?")).toEqual({ kind: "text", text: "Why?" });
    expect(read({ question: "Why?", limit: 3 })).toEqual({ kind: "none" });
    expect(read({ messages: ["not a message"] })).toEqual({ kind: "none" });
    expect(read({ limit: 3 })).toEqual({ kind: "none" });
    expect(read(null)).toEqual({ kind: "none" });
  });
});

describe("previewGist", () => {
  it("says the last message, a tool call, or the likeliest text", () => {
    expect(
      previewGist(
        JSON.stringify({
          choices: [{ message: { role: "assistant", content: "Two\n lines" } }],
        }),
      ),
    ).toBe("Two lines");
    expect(
      previewGist(
        '{"messages":[{"role":"ai","content":"","tool_calls":[{"name":"f","args":{}}]}]}',
      ),
    ).toBe("calls f({})");
    expect(previewGist('{"seconds":1,"query":"cars"}')).toBe("cars");
    expect(previewGist('{"wrapped":{"answer":"yes","n":1}}')).toBe("yes");
    expect(previewGist('{"n":1.50}')).toBe('{"n": 1.50}');
  });

  it("says when a message is empty, and nothing for no value", () => {
    expect(previewGist('{"choices":[{"message":{"role":"assistant","content":""}}]}')).toBe(
      "(empty message)",
    );
    for (const nothing of [null, undefined, "", "null", "{}", "[]"]) {
      expect(previewGist(nothing)).toBeNull();
    }
  });

  it("reads a preview cut anywhere", () => {
    const whole = JSON.stringify({
      n: [1.5, true],
      messages: [{ role: "user", content: 'a"\\é\n' }],
    });
    const unread = Array.from({ length: whole.length - 1 }, (_, index) =>
      whole.slice(0, index + 1),
    ).filter((cut) => {
      const closed = closeJson(cut);
      return closed === null || JSON.parse(closed) === undefined;
    });
    expect(unread).toEqual([]);
    expect(previewGist(`{"output":"${"long ".repeat(400)}`)).toMatch(/^long long/);
    expect(previewGist('{"output":"caf\\u00')).toBe("caf");
  });

  it("shows text that is not JSON as it is", () => {
    expect(closeJson("]")).toBeNull();
    expect(previewGist("not\njson")).toBe("not json");
  });
});

describe("compactJson", () => {
  it("keeps the source text of every number", () => {
    const text = '{"a": [1.50, 1E5, null, true], "b": "x"}';
    expect(compactJson(parseJson(text))).toBe(text);
  });
});

describe("the Responses API", () => {
  it("reads what was asked and what came back, without the model's notes to itself", () => {
    expect(
      read({ instructions: "Be brief", input: [{ role: "user", content: "Why?" }] }),
    ).toMatchObject({ messages: [{ role: "system", text: "Be brief" }, { text: "Why?" }] });
    expect(read({ model: "m", input: "Why?" })).toMatchObject({
      messages: [{ role: "user", text: "Why?" }],
    });
    expect(
      read({
        output: [
          { type: "reasoning", summary: [] },
          { type: "function_call", call_id: "c1", name: "search", arguments: "{}" },
          {
            type: "message",
            role: "assistant",
            content: [{ type: "output_text", text: "Because" }],
          },
        ],
      }),
    ).toEqual({
      kind: "messages",
      messages: [
        { role: "assistant", text: "", toolCalls: [{ name: "search", args: "{}" }] },
        { role: "assistant", text: "Because", toolCalls: [] },
      ],
    });
  });
});
