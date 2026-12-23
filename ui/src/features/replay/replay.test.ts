import { describe, expect, it } from "vitest";

import { parseJson } from "../../api/json-lossless.ts";
import type { DecodedRun } from "../../workers/decoders.ts";
import { compactJson } from "../trace/readable.ts";
import type { StepRow } from "../trace/trace-model.ts";
import { canBeTyped, commandOf, guessAgent, needYes } from "./command.ts";
import { answerRefusal, canReplay, objectIn, textsOf, withTexts } from "./edit.ts";
import { stepsFrom } from "./steps.ts";

const node = (value: unknown) => parseJson(JSON.stringify(value));
const labels = (value: unknown) => textsOf(node(value)).map(({ label, text }) => [label, text]);

describe("what can be changed in a payload", () => {
  it("is each text of a conversation, and what a model calls its tools with", () => {
    const call = { id: "c1", type: "function", function: { name: "search", arguments: '{"q":1}' } };
    expect(
      labels({
        model: "m",
        messages: [
          { role: "system", content: "Be brief" },
          {
            role: "user",
            content: [
              { type: "text", text: "Why?" },
              { type: "image_url", image_url: {} },
            ],
          },
          { role: "assistant", content: "", tool_calls: [call] },
        ],
      }),
    ).toEqual([
      ["system", "Be brief"],
      ["user", "Why?"],
      ["assistant calls search", '{"q":1}'],
    ]);
    expect(
      labels({ choices: [{ index: 0, message: { role: "assistant", content: "Because." } }] }),
    ).toEqual([["assistant", "Because."]]);
  });

  it("is the one text of a tool, and nothing by itself in a record", () => {
    expect(labels({ output: "sunny" })).toEqual([["output", "sunny"]]);
    expect(labels({ city: "Izmir", days: 2 })).toEqual([]);
    expect(labels({ output: [1, 2] })).toEqual([]);
  });

  it("changes a text and keeps the rest, digits included", () => {
    const value = parseJson(
      '{"messages":[{"role":"user","content":"a","seed":12345678901234567890}],"top_p":1.0}',
    );
    const [text] = textsOf(value);
    expect(text).toBeDefined();
    const changed = withTexts(value, text ? [{ ...text, text: 'b"' }] : []);
    expect(compactJson(changed)).toBe(
      '{"messages": [{"role": "user", "content": "b\\"", "seed": 12345678901234567890}], "top_p": 1.0}',
    );
  });

  it("takes typed JSON as it is, and says what is wrong with it", () => {
    expect(objectIn('{"a": 1.50}')).toEqual({ json: '{"a": 1.50}' });
    expect(objectIn("[1]")).toEqual({ problem: expect.stringContaining("JSON object") });
    expect(objectIn('{"a": }')).toEqual({ problem: expect.stringMatching(/^Line 1, column 7/) });
  });
});

describe("which steps are offered", () => {
  const run = (fields: Partial<DecodedRun>) =>
    ({ metadata: { ls_method: "traceable" }, parent_run_id: "p", ...fields }) as DecodedRun;

  it("is what the LangSmith SDK traced inside an agent", () => {
    expect(canReplay(run({}))).toBe(true);
    expect(canReplay(run({ parent_run_id: null }))).toBe(false);
    expect(canReplay(run({ metadata: {} }))).toBe(false);
  });

  it.each([
    ["a streamed answer", { name: "ChatOpenAI" }, { stream: true }, {}, "stream"],
    ["Anthropic's client", { name: "ChatAnthropic" }, {}, {}, "Anthropic"],
    ["the Responses API", { name: "ChatOpenAI" }, {}, { object: "response" }, "Responses"],
  ])("says that %s cannot be given back", (_, fields, inputs, outputs, word) => {
    const step = run({ run_type: "llm", ...fields });
    expect(answerRefusal(step, node(inputs), node(outputs))).toContain(word);
    expect(answerRefusal({ ...step, run_type: "tool" }, node(inputs), node(outputs))).toBeNull();
  });

  it("takes another answer for a chat completion", () => {
    const step = run({ run_type: "llm", name: "ChatOpenAI" });
    expect(answerRefusal(step, node({}), node({ object: "chat.completion" }))).toBeNull();
  });
});

describe("the command", () => {
  it("quotes what a shell would act on", () => {
    expect(commandOf("id-1", "shop.agent:run", ["search", "it's $(rm -rf ~)", "-x"])).toBe(
      "orrery-replay id-1 shop.agent:run --allow=search --allow='it'\\''s $(rm -rf ~)' --allow=-x",
    );
  });

  it("does not hold a name with characters a reader cannot see", () => {
    expect(canBeTyped("web arama")).toBe(true);
    for (const name of ["", "a\nb", "a\u001b[201~b", "a\u202eb", "a\u2028b"]) {
      expect(canBeTyped(name)).toBe(false);
    }
  });

  it("starts from the name of the trace when that can be a function", () => {
    expect(guessAgent("answer_ticket")).toBe("my_agent:answer_ticket");
    expect(guessAgent("Answer a ticket")).toBe("my_agent:run");
    expect(guessAgent(null)).toBe("my_agent:run");
  });
});

let nextRow = 0;
const row = (name: string, runType: string, depth: number, fields: Partial<StepRow> = {}) => {
  nextRow += 1;
  return {
    id: `${name}-${nextRow}`,
    name,
    runType,
    depth,
    startMs: nextRow,
    hasChildren: false,
    placeholder: false,
    ...fields,
  } as StepRow;
};

describe("the steps of a trace", () => {
  const rows = [
    row("run", "chain", 0, { hasChildren: true }),
    row("manual", "retriever", 1),
    row("turn", "chain", 1, { hasChildren: true }),
    row("ChatOpenAI", "llm", 2),
    row("search", "tool", 2),
    row("turn", "chain", 1, { hasChildren: true }),
    row("save", "chain", 2),
    row("send", "tool", 2, { hasChildren: true }),
    row("search", "tool", 2),
  ];
  const id = (index: number) => rows[index]?.id ?? "";

  it("need a yes unless they are model calls or only held others", () => {
    expect(needYes(rows, id(7))).toEqual(["send", "manual", "search", "save"]);
    // One that also did something of its own is not only a wrapper.
    expect(needYes([...rows, row("turn", "chain", 1)], id(3))).toContain("turn");
  });

  it("are shown from the changed one on, without what only held others", () => {
    expect(stepsFrom(rows, id(4)).map((step) => step.name)).toEqual([
      "search",
      "save",
      "send",
      "search",
    ]);
    expect(stepsFrom(rows, null).map((step) => step.name)).toHaveLength(6);
    expect(stepsFrom(rows, id(2))[0]?.name).toBe("turn");
  });
});
