import { describe, expect, it, vi } from "vitest";

import { RawReply, fakeApi } from "../test/fake-api.ts";
import { apiClient } from "./client.ts";
import {
  JsonText,
  JsonTextError,
  bodyText,
  exactMember,
  parseExact,
  parseJsonText,
  prettyJson,
} from "./json-text.ts";

describe("parseJsonText", () => {
  it("reads the whole grammar", () => {
    const text = '{"a": [1, -2.5e+3, "x\\n", true, false, null], "b": {}}';
    expect(parseJsonText(text).kind).toBe("object");
  });

  it.each([
    ['{"a": 1,}', "quoted key"],
    ['{"a" 1}', "':'"],
    ["[1, 2", "',' or ']'"],
    ["01", "unexpected text"],
    ["nul", "expected a value"],
    ['"unclosed', "not closed"],
    ['{"a": 1} x', "unexpected text"],
  ])("refuses %s and says why", (text, reason) => {
    expect(() => parseJsonText(text)).toThrow(reason);
  });

  it("names the line and column of a problem", () => {
    let thrown: unknown;
    try {
      parseJsonText('{\n  "a": 1\n  "b": 2\n}');
    } catch (error) {
      thrown = error;
    }
    expect(thrown).toBeInstanceOf(JsonTextError);
    expect(thrown).toMatchObject({ line: 3, column: 3 });
    expect((thrown as Error).message).toContain("Line 3, column 3");
  });

  it("refuses nesting past its limit instead of overflowing the stack", () => {
    const deep = "[".repeat(600) + "]".repeat(600);
    expect(() => parseJsonText(deep)).toThrow("nested more than");
  });

  it("refuses a control character inside a string", () => {
    expect(() => parseJsonText('"a\u0001b"')).toThrow("invalid character");
  });
});

describe("prettyJson", () => {
  it("keeps every number as it was written", () => {
    const text = '{"big":12345678901234567890,"neg":-0,"exp":1E+2,"trailing":1.10}';
    const pretty = prettyJson(text);
    expect(pretty).toContain("12345678901234567890");
    expect(pretty).toContain("-0");
    expect(pretty).toContain("1E+2");
    expect(pretty).toContain("1.10");
  });

  it("indents, and leaves empty containers on one line", () => {
    expect(prettyJson('{"a":[1,{}],"b":[]}')).toBe(
      '{\n  "a": [\n    1,\n    {}\n  ],\n  "b": []\n}',
    );
  });
});

describe("a response read as text", () => {
  it("gives the typed fields and the exact text of a payload", () => {
    const exact = parseExact<{ id: string; inputs: unknown }>(
      '{"id":"a","inputs":{"n":12345678901234567890},"outputs":null}',
    );
    expect(exact.value.id).toBe("a");
    expect(exactMember(exact, "inputs")).toBe('{"n":12345678901234567890}');
    expect(exactMember(exact, "outputs")).toBeNull();
    expect(exactMember(exact, "absent")).toBeNull();
  });

  it("takes the last of a duplicated key", () => {
    const exact = parseExact<object>('{"a":1,"a":2}');
    expect(exactMember(exact, "a")).toBe("2");
  });
});

describe("a request body with exact text", () => {
  it("splices the text in, unchanged, and serializes the rest", () => {
    const body = {
      name: "x",
      skipped: undefined,
      inputs: new JsonText('{"n": 12345678901234567890}'),
      list: [new JsonText("1.10"), "b"],
    };
    expect(bodyText(body)).toBe(
      '{"name":"x","inputs":{"n": 12345678901234567890},"list":[1.10,"b"]}',
    );
  });

  it("goes through the client as it was typed", async () => {
    const api = fakeApi({ "POST /datasets": () => new RawReply("{}") });
    vi.stubGlobal("fetch", api.fetch);
    try {
      await apiClient({ workspaceId: "w" }).post("/datasets", {
        body: new JsonText('{"name":"x","metadata":{"n":12345678901234567890}}') as never,
      });
      expect(api.requests[0]?.rawBody).toBe('{"name":"x","metadata":{"n":12345678901234567890}}');
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("the client's text and blob reads", () => {
  it("returns the body as it was sent, and as a Blob for a download", async () => {
    const api = fakeApi({
      "GET /datasets": () => new RawReply('{"n":12345678901234567890}'),
      "GET /datasets/{dataset_id}/examples/{example_id}/attachments/{name}": () =>
        new RawReply("bytes", "application/octet-stream"),
    });
    vi.stubGlobal("fetch", api.fetch);
    try {
      const client = apiClient({ workspaceId: "w" });
      expect(await client.getText("/datasets")).toBe('{"n":12345678901234567890}');
      const blob = await client.getBlob(
        "/datasets/{dataset_id}/examples/{example_id}/attachments/{name}",
        { path: { dataset_id: "a", example_id: "b", name: "c.txt" } },
      );
      expect(await blob.text()).toBe("bytes");
      expect(api.requests[1]?.path).toContain("attachments/c.txt");
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
