import { describe, expect, it } from "vitest";

import {
  JsonSyntaxError,
  initialFolds,
  parseJson,
  prettyLines,
  toPlain,
  visibleLines,
} from "./json-lossless.ts";

describe("parseJson", () => {
  it("keeps every number's source text", () => {
    const node = parseJson("[12345678901234567890, 1.10, -0.0e+1, 1e400]");
    expect(node).toEqual({
      type: "array",
      items: [
        { type: "number", raw: "12345678901234567890" },
        { type: "number", raw: "1.10" },
        { type: "number", raw: "-0.0e+1" },
        { type: "number", raw: "1e400" },
      ],
    });
  });

  it("decodes strings, escapes and surrogate pairs", () => {
    const node = parseJson('"a\\n\\"\\\\\\u00e9\\ud83d\\ude00"');
    expect(node).toEqual({ type: "string", value: 'a\n"\\é😀' });
  });

  it("keeps a repeated key in the order it came", () => {
    expect(parseJson('{"a":1,"a":2}')).toEqual({
      type: "object",
      entries: [
        ["a", { type: "number", raw: "1" }],
        ["a", { type: "number", raw: "2" }],
      ],
    });
  });

  it("refuses what is not JSON", () => {
    const bad = [
      "",
      "[1,]",
      "{a:1}",
      '{"a" 1}',
      "[1 2]",
      "01",
      "1.",
      '"a',
      '"\\x"',
      '"\\u12"',
      '"a\nb"',
      "1 2",
      "NaN",
    ];
    for (const text of bad) {
      expect(() => parseJson(text)).toThrow(JsonSyntaxError);
    }
  });

  it("does not overflow on deep nesting", () => {
    const depth = 200_000;
    const node = parseJson(`${"[".repeat(depth)}1${"]".repeat(depth)}`);
    expect(node.type).toBe("array");
    expect(prettyLines(node)).toHaveLength(depth * 2 + 1);
  });

  it("gives ordinary values for plain fields", () => {
    expect(toPlain(parseJson('{"a":[1,"b",null,true]}'))).toEqual({ a: [1, "b", null, true] });
  });
});

describe("prettyLines", () => {
  it("writes one line per scalar and bracket, with commas and matching close lines", () => {
    const lines = prettyLines(parseJson('{"a":[1,{}],"b":"x"}'));
    expect(lines.map((line) => [line.depth, line.key, line.kind, line.text, line.comma])).toEqual([
      [0, null, "open", "{", false],
      [1, "a", "open", "[", false],
      [2, null, "number", "1", true],
      [2, null, "literal", "{}", false],
      [1, null, "close", "]", true],
      [1, "b", "string", "x", false],
      [0, null, "close", "}", false],
    ]);
    expect(lines[0]?.closeAt).toBe(6);
    expect(lines[0]?.size).toBe(2);
    expect(lines[1]?.closeAt).toBe(4);
  });

  it("writes a bare scalar as one line", () => {
    expect(prettyLines(parseJson('"hello"'))).toEqual([
      { depth: 0, key: null, comma: false, kind: "string", text: "hello" },
    ]);
  });
});

describe("folding", () => {
  const lines = prettyLines(parseJson('{"a":[1,2],"b":{"c":3},"d":4}'));

  it("hides what is between the brackets of a folded line, and keeps its close out too", () => {
    expect(visibleLines(lines, new Set())).toHaveLength(lines.length);
    const shown = visibleLines(lines, new Set([1]));
    expect(shown.map((index) => lines[index]?.key ?? lines[index]?.text)).toEqual([
      "{",
      "a",
      "b",
      "c",
      "}",
      "d",
      "}",
    ]);
  });

  it("opens a small value whole", () => {
    expect(initialFolds(lines).size).toBe(0);
  });

  it("shows a large value's first level only", () => {
    const items = Array.from({ length: 300 }, (_, i) => `{"n":${i}}`).join(",");
    const large = prettyLines(parseJson(`{"items":[${items}],"more":{"x":1}}`));
    const folded = initialFolds(large);
    const shown = visibleLines(large, folded);
    expect(shown.map((index) => large[index]?.key ?? large[index]?.text)).toEqual([
      "{",
      "items",
      "more",
      "}",
    ]);
  });
});
