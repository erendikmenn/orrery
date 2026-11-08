/**
 * JSON that keeps its text. `JSON.parse` rounds a number outside binary64, and
 * re-serializing what it returned would send the rounded value back, so payloads are read
 * and written as text: docs/ui.md section 4.7. Only the structure is parsed here. A
 * number, or a string, keeps the source text it came with.
 */

const MAX_DEPTH = 500;

export class JsonTextError extends Error {
  override readonly name = "JsonTextError";
  readonly offset: number;
  readonly line: number;
  readonly column: number;

  constructor(message: string, text: string, offset: number) {
    const before = text.slice(0, offset);
    const line = before.split("\n").length;
    const column = offset - before.lastIndexOf("\n");
    super(`Line ${line}, column ${column}: ${message}`);
    this.offset = offset;
    this.line = line;
    this.column = column;
  }
}

export type JsonNode =
  | { kind: "object"; start: number; end: number; members: { key: string; value: JsonNode }[] }
  | { kind: "array"; start: number; end: number; items: JsonNode[] }
  | { kind: "string" | "number" | "true" | "false" | "null"; start: number; end: number };

const NUMBER = /-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/y;
// oxlint-disable-next-line no-control-regex -- control characters are what JSON forbids in a string
const STRING = /"(?:[^"\\\u0000-\u001f]|\\(?:["\\/bfnrt]|u[0-9a-fA-F]{4}))*"/y;

function parser(text: string) {
  let index = 0;

  const fail = (message: string): never => {
    throw new JsonTextError(message, text, index);
  };

  const skipSpace = () => {
    while (index < text.length) {
      const code = text.charCodeAt(index);
      if (code === 32 || code === 10 || code === 13 || code === 9) {
        index += 1;
      } else {
        return;
      }
    }
  };

  const match = (pattern: RegExp): string | null => {
    pattern.lastIndex = index;
    const found = pattern.exec(text);
    return found === null ? null : found[0];
  };

  const parseString = (): number => {
    const found = match(STRING);
    if (found === null) {
      fail("this string is not closed or has an invalid character or escape");
    }
    index += (found as string).length;
    return index;
  };

  const parseValue = (depth: number): JsonNode => {
    if (depth > MAX_DEPTH) {
      fail(`nested more than ${MAX_DEPTH} levels deep`);
    }
    skipSpace();
    const start = index;
    const first = text[index];
    if (first === "{") {
      return parseObject(start, depth);
    }
    if (first === "[") {
      return parseArray(start, depth);
    }
    if (first === '"') {
      parseString();
      return { kind: "string", start, end: index };
    }
    for (const [word, kind] of [
      ["true", "true"],
      ["false", "false"],
      ["null", "null"],
    ] as const) {
      if (text.startsWith(word, index)) {
        index += word.length;
        return { kind, start, end: index };
      }
    }
    const number = match(NUMBER);
    if (number !== null) {
      index += number.length;
      return { kind: "number", start, end: index };
    }
    return fail(index >= text.length ? "the text ends too early" : "expected a value here");
  };

  const parseObject = (start: number, depth: number): JsonNode => {
    index += 1;
    skipSpace();
    const members: { key: string; value: JsonNode }[] = [];
    if (text[index] === "}") {
      index += 1;
      return { kind: "object", start, end: index, members };
    }
    for (;;) {
      skipSpace();
      if (text[index] !== '"') {
        fail("expected a quoted key here");
      }
      const keyStart = index;
      parseString();
      const key = JSON.parse(text.slice(keyStart, index)) as string;
      skipSpace();
      if (text[index] !== ":") {
        fail("expected ':' after this key");
      }
      index += 1;
      const value = parseValue(depth + 1);
      members.push({ key, value });
      skipSpace();
      if (text[index] === ",") {
        index += 1;
      } else if (text[index] === "}") {
        index += 1;
        return { kind: "object", start, end: index, members };
      } else {
        return fail("expected ',' or '}' here");
      }
    }
  };

  const parseArray = (start: number, depth: number): JsonNode => {
    index += 1;
    skipSpace();
    const items: JsonNode[] = [];
    if (text[index] === "]") {
      index += 1;
      return { kind: "array", start, end: index, items };
    }
    for (;;) {
      items.push(parseValue(depth + 1));
      skipSpace();
      if (text[index] === ",") {
        index += 1;
      } else if (text[index] === "]") {
        index += 1;
        return { kind: "array", start, end: index, items };
      } else {
        return fail("expected ',' or ']' here");
      }
    }
  };

  return {
    /** Parses the whole text as one value. */
    parseDocument(): JsonNode {
      const value = parseValue(0);
      skipSpace();
      if (index < text.length) {
        fail("unexpected text after the JSON value");
      }
      return value;
    },
  };
}

/** The structure of `text`. Throws a `JsonTextError` that names the line and column. */
export function parseJsonText(text: string): JsonNode {
  return parser(text).parseDocument();
}

/** The value of `key`: the last one, the rule of orrery's canonical JSON. */
export function memberOf(node: JsonNode, key: string): JsonNode | undefined {
  if (node.kind !== "object") {
    return undefined;
  }
  for (let index = node.members.length - 1; index >= 0; index -= 1) {
    const member = node.members[index];
    if (member?.key === key) {
      return member.value;
    }
  }
  return undefined;
}

/** A response read as text: its typed fields, and the exact text of its payloads. */
export type ExactJson<Value> = {
  /** The parsed response. Trust it for ids and counts, not for what a payload holds. */
  value: Value;
  text: string;
  root: JsonNode;
};

export function parseExact<Value>(text: string): ExactJson<Value> {
  return { value: JSON.parse(text) as Value, text, root: parseJsonText(text) };
}

/** The source text of a node. */
export const sourceOf = (text: string, node: JsonNode): string => text.slice(node.start, node.end);

/** The exact text of the value of `key`. Null when it is absent or JSON null. */
export function exactMember(
  exact: { text: string; root: JsonNode },
  key: string,
  node: JsonNode = exact.root,
): string | null {
  const value = memberOf(node, key);
  return value === undefined || value.kind === "null" ? null : sourceOf(exact.text, value);
}

const INDENT = "  ";

function writePretty(text: string, node: JsonNode, depth: number, out: string[]): void {
  if (node.kind === "object") {
    if (node.members.length === 0) {
      out.push("{}");
      return;
    }
    const inner = INDENT.repeat(depth + 1);
    out.push("{\n");
    node.members.forEach((member, index) => {
      out.push(inner, JSON.stringify(member.key), ": ");
      writePretty(text, member.value, depth + 1, out);
      out.push(index === node.members.length - 1 ? "\n" : ",\n");
    });
    out.push(INDENT.repeat(depth), "}");
    return;
  }
  if (node.kind === "array") {
    if (node.items.length === 0) {
      out.push("[]");
      return;
    }
    const inner = INDENT.repeat(depth + 1);
    out.push("[\n");
    node.items.forEach((item, index) => {
      out.push(inner);
      writePretty(text, item, depth + 1, out);
      out.push(index === node.items.length - 1 ? "\n" : ",\n");
    });
    out.push(INDENT.repeat(depth), "]");
    return;
  }
  out.push(sourceOf(text, node));
}

/** `text`, indented. Numbers and strings stay exactly as they are in `text`. */
export function prettyJson(text: string): string {
  const out: string[] = [];
  writePretty(text, parseJsonText(text), 0, out);
  return out.join("");
}

/** The text to send where the contract takes `Value`, exactly as typed. */
export class JsonText {
  readonly text: string;

  constructor(text: string) {
    this.text = text;
  }
}

/** The type lets a field of the generated types hold text that goes out as it is. */
export const exactJson = <Value>(text: string): Value => new JsonText(text) as unknown as Value;

const isPlain = (value: object): boolean => {
  const prototype = Object.getPrototypeOf(value) as unknown;
  return prototype === Object.prototype || prototype === null;
};

/** The body of a request. Text in `JsonText` is spliced in, unchanged. */
export function bodyText(value: unknown): string {
  if (value instanceof JsonText) {
    return value.text;
  }
  if (Array.isArray(value)) {
    return `[${value.map((item) => bodyText(item)).join(",")}]`;
  }
  if (typeof value === "object" && value !== null && isPlain(value)) {
    const members = Object.entries(value)
      .filter(([, member]) => member !== undefined)
      .map(([key, member]) => `${JSON.stringify(key)}:${bodyText(member)}`);
    return `{${members.join(",")}}`;
  }
  return JSON.stringify(value);
}
