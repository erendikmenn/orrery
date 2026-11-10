/**
 * JSON that keeps its text. `JSON.parse` rounds a number outside binary64, and
 * re-serializing what it returned would send the rounded value back, so payloads are read
 * and written as text: docs/ui.md section 4.7. Only the structure is parsed here. A
 * number, or a string, keeps the source text it came with.
 */

/** The deepest the server stores a value: MAX_DEPTH in crates/orrery-core/src/json.rs. */
const MAX_DEPTH = 1_000;
/** A response holds a stored value inside its own objects and arrays. */
const RESPONSE_MAX_DEPTH = MAX_DEPTH + 8;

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

const QUOTE = 34;
const BACKSLASH = 92;
const SIMPLE_ESCAPES = '"\\/bfnrt';

const isDigit = (code: number): boolean => code >= 48 && code <= 57;
const isHex = (code: number): boolean =>
  isDigit(code) || (code >= 65 && code <= 70) || (code >= 97 && code <= 102);

type Frame =
  | {
      kind: "object";
      start: number;
      members: { key: string; value: JsonNode }[];
      key: string;
    }
  | { kind: "array"; start: number; items: JsonNode[] };

/**
 * Loops over the text and no regular expression: a backtracking one runs out of stack on
 * one long string, and the server stores strings of many megabytes.
 */
function parser(text: string, maxDepth: number) {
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

  /** The end of the escape at `at`, or -1 when it is not one. */
  const escapeEnd = (at: number): number => {
    const next = text.charAt(at + 1);
    if (next === "u") {
      for (let hex = at + 2; hex < at + 6; hex += 1) {
        if (!isHex(text.charCodeAt(hex))) {
          return -1;
        }
      }
      return at + 6;
    }
    return next !== "" && SIMPLE_ESCAPES.includes(next) ? at + 2 : -1;
  };

  const parseString = (): void => {
    let at = index + 1;
    for (;;) {
      const code = text.charCodeAt(at);
      if (code === QUOTE) {
        index = at + 1;
        return;
      }
      // Past the end of the text the code is NaN, and the comparison below refuses it.
      if (code === BACKSLASH) {
        at = escapeEnd(at);
      } else {
        at = code >= 32 ? at + 1 : -1;
      }
      if (at === -1) {
        fail("this string is not closed or has an invalid character or escape");
      }
    }
  };

  const skipDigits = (from: number): number => {
    let at = from;
    while (isDigit(text.charCodeAt(at))) {
      at += 1;
    }
    return at;
  };

  /** Moves past a number. False when there is none here. */
  const parseNumber = (): boolean => {
    let at = text[index] === "-" ? index + 1 : index;
    if (text[at] === "0") {
      at += 1;
    } else if (isDigit(text.charCodeAt(at))) {
      at = skipDigits(at);
    } else {
      return false;
    }
    if (text[at] === "." && isDigit(text.charCodeAt(at + 1))) {
      at = skipDigits(at + 1);
    }
    if (text[at] === "e" || text[at] === "E") {
      const digits = text[at + 1] === "+" || text[at + 1] === "-" ? at + 2 : at + 1;
      if (isDigit(text.charCodeAt(digits))) {
        at = skipDigits(digits);
      }
    }
    index = at;
    return true;
  };

  /** A string, number or literal at `start`. */
  const parseScalar = (start: number): JsonNode => {
    if (text[index] === '"') {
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
    if (parseNumber()) {
      return { kind: "number", start, end: index };
    }
    return fail(index >= text.length ? "the text ends too early" : "expected a value here");
  };

  const parseKey = (): string => {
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
    return key;
  };

  /** Parses one complete value, without recursion: nesting depth must not reach the stack. */
  const parseDocument = (): JsonNode => {
    const stack: Frame[] = [];
    for (;;) {
      skipSpace();
      const start = index;
      const first = text[index];
      let value: JsonNode;
      if (first === "{" || first === "[") {
        if (stack.length >= maxDepth) {
          fail(`nested more than ${maxDepth} levels deep`);
        }
        index += 1;
        skipSpace();
        if (first === "{" && text[index] === "}") {
          index += 1;
          value = { kind: "object", start, end: index, members: [] };
        } else if (first === "[" && text[index] === "]") {
          index += 1;
          value = { kind: "array", start, end: index, items: [] };
        } else if (first === "{") {
          stack.push({ kind: "object", start, members: [], key: parseKey() });
          continue;
        } else {
          stack.push({ kind: "array", start, items: [] });
          continue;
        }
      } else {
        value = parseScalar(start);
      }

      // The value is complete: it goes into its parent, and may complete the parent too.
      for (;;) {
        const top = stack.at(-1);
        skipSpace();
        if (top === undefined) {
          if (index < text.length) {
            fail("unexpected text after the JSON value");
          }
          return value;
        }
        if (top.kind === "object") {
          top.members.push({ key: top.key, value });
          if (text[index] === ",") {
            index += 1;
            top.key = parseKey();
            break;
          }
          if (text[index] !== "}") {
            return fail("expected ',' or '}' here");
          }
          index += 1;
          stack.pop();
          value = { kind: "object", start: top.start, end: index, members: top.members };
        } else {
          top.items.push(value);
          if (text[index] === ",") {
            index += 1;
            break;
          }
          if (text[index] !== "]") {
            return fail("expected ',' or ']' here");
          }
          index += 1;
          stack.pop();
          value = { kind: "array", start: top.start, end: index, items: top.items };
        }
      }
    }
  };

  return { parseDocument };
}

/** The structure of `text`. Throws a `JsonTextError` that names the line and column. */
export function parseJsonText(text: string, maxDepth: number = MAX_DEPTH): JsonNode {
  return parser(text, maxDepth).parseDocument();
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
  return {
    value: JSON.parse(text) as Value,
    text,
    root: parseJsonText(text, RESPONSE_MAX_DEPTH),
  };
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
