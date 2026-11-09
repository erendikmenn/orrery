/**
 * JSON that keeps every number's source text. `JSON.parse` would round a payload number
 * (ADR 0024), so payloads are read with this instead. docs/ui.md section 4.7.
 */

export type JsonNode =
  | { type: "null" }
  | { type: "boolean"; value: boolean }
  | { type: "number"; raw: string }
  | { type: "string"; value: string }
  | { type: "array"; items: JsonNode[] }
  | { type: "object"; entries: [string, JsonNode][] };

/** Where the text stopped being JSON. */
export class JsonSyntaxError extends Error {
  override readonly name = "JsonSyntaxError";
  readonly offset: number;

  constructor(message: string, offset: number) {
    super(`${message} at offset ${offset}`);
    this.offset = offset;
  }
}

const NUMBER = /-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/y;
const WHITESPACE = /[ \t\r\n]*/y;

type Frame =
  | { kind: "array"; node: { type: "array"; items: JsonNode[] } }
  | {
      kind: "object";
      node: { type: "object"; entries: [string, JsonNode][] };
      key: string;
    };

const ESCAPES: Record<string, string> = {
  '"': '"',
  "\\": "\\",
  "/": "/",
  b: "\b",
  f: "\f",
  n: "\n",
  r: "\r",
  t: "\t",
};

/**
 * Parses strict JSON (RFC 8259) without recursion: a payload's nesting depth must not be
 * able to overflow the stack. Numbers keep their source text. A key that repeats stays in
 * the order it came, because what was sent is what is shown.
 */
export function parseJson(text: string): JsonNode {
  let at = 0;

  const fail = (message: string): never => {
    throw new JsonSyntaxError(message, at);
  };

  const skipSpace = () => {
    WHITESPACE.lastIndex = at;
    WHITESPACE.test(text);
    at = WHITESPACE.lastIndex;
  };

  const readString = (): string => {
    // The caller saw the opening quote.
    at += 1;
    let out = "";
    let runStart = at;
    for (;;) {
      if (at >= text.length) {
        return fail("unterminated string");
      }
      const code = text.charCodeAt(at);
      if (code === 34) {
        out += text.slice(runStart, at);
        at += 1;
        return out;
      }
      if (code < 32) {
        return fail("unescaped control character");
      }
      if (code !== 92) {
        at += 1;
        continue;
      }
      out += text.slice(runStart, at);
      const escape = text[at + 1];
      if (escape === "u") {
        const hex = text.slice(at + 2, at + 6);
        if (!/^[0-9a-fA-F]{4}$/.test(hex)) {
          return fail("bad unicode escape");
        }
        out += String.fromCharCode(Number.parseInt(hex, 16));
        at += 6;
      } else {
        const replacement = escape === undefined ? undefined : ESCAPES[escape];
        if (replacement === undefined) {
          return fail("bad escape");
        }
        out += replacement;
        at += 2;
      }
      runStart = at;
    }
  };

  const readKey = (): string => {
    if (text[at] !== '"') {
      return fail("expected a key");
    }
    const key = readString();
    skipSpace();
    if (text[at] !== ":") {
      return fail("expected a colon");
    }
    at += 1;
    return key;
  };

  const readScalar = (): JsonNode => {
    const char = text[at];
    if (char === '"') {
      return { type: "string", value: readString() };
    }
    if (text.startsWith("true", at)) {
      at += 4;
      return { type: "boolean", value: true };
    }
    if (text.startsWith("false", at)) {
      at += 5;
      return { type: "boolean", value: false };
    }
    if (text.startsWith("null", at)) {
      at += 4;
      return { type: "null" };
    }
    NUMBER.lastIndex = at;
    const match = NUMBER.exec(text);
    if (!match) {
      return fail("expected a value");
    }
    at += match[0].length;
    return { type: "number", raw: match[0] };
  };

  const stack: Frame[] = [];

  for (;;) {
    skipSpace();
    let value: JsonNode;
    const char = text[at];
    if (char === "{") {
      at += 1;
      skipSpace();
      if (text[at] === "}") {
        at += 1;
        value = { type: "object", entries: [] };
      } else {
        stack.push({ kind: "object", node: { type: "object", entries: [] }, key: readKey() });
        continue;
      }
    } else if (char === "[") {
      at += 1;
      skipSpace();
      if (text[at] === "]") {
        at += 1;
        value = { type: "array", items: [] };
      } else {
        stack.push({ kind: "array", node: { type: "array", items: [] } });
        continue;
      }
    } else {
      value = readScalar();
    }

    // The value is complete: it goes into its parent, and may complete the parent too.
    for (;;) {
      const top = stack.at(-1);
      if (!top) {
        skipSpace();
        if (at !== text.length) {
          return fail("unexpected text after the value");
        }
        return value;
      }
      skipSpace();
      const separator = text[at];
      if (top.kind === "array") {
        top.node.items.push(value);
        if (separator === ",") {
          at += 1;
          break;
        }
        if (separator !== "]") {
          return fail("expected a comma or a closing bracket");
        }
      } else {
        top.node.entries.push([top.key, value]);
        if (separator === ",") {
          at += 1;
          skipSpace();
          top.key = readKey();
          break;
        }
        if (separator !== "}") {
          return fail("expected a comma or a closing brace");
        }
      }
      at += 1;
      stack.pop();
      value = top.node;
    }
  }
}

/** A JsonNode as ordinary JavaScript, for fields that are not payloads. */
export function toPlain(node: JsonNode): unknown {
  switch (node.type) {
    case "null":
      return null;
    case "boolean":
    case "string":
      return node.value;
    case "number":
      return Number(node.raw);
    case "array":
      return node.items.map(toPlain);
    case "object":
      return Object.fromEntries(node.entries.map(([key, value]) => [key, toPlain(value)]));
  }
}

export type JsonLine = {
  depth: number;
  key: string | null;
  kind: "string" | "number" | "literal" | "open" | "close";
  /** A string's text, a number's source text, or the bracket on this line. */
  text: string;
  comma: boolean;
  /** On an `open` line: the index of the line that closes it. */
  closeAt?: number;
  /** On an `open` line: how many entries are between the brackets. */
  size?: number;
};

type LineFrame = {
  node: Extract<JsonNode, { type: "array" | "object" }>;
  next: number;
  open: number;
  comma: boolean;
};

const scalarLine = (
  node: Exclude<JsonNode, { type: "array" | "object" }>,
): Pick<JsonLine, "kind" | "text"> => {
  switch (node.type) {
    case "string":
      return { kind: "string", text: node.value };
    case "number":
      return { kind: "number", text: node.raw };
    case "boolean":
      return { kind: "literal", text: String(node.value) };
    case "null":
      return { kind: "literal", text: "null" };
  }
};

const entryCount = (node: LineFrame["node"]): number =>
  node.type === "array" ? node.items.length : node.entries.length;

/** A value as pretty-printed lines, one per scalar and bracket. Done off the main thread. */
export function prettyLines(root: JsonNode): JsonLine[] {
  const lines: JsonLine[] = [];
  const stack: LineFrame[] = [];

  const emit = (node: JsonNode, key: string | null, depth: number, comma: boolean) => {
    if (node.type !== "array" && node.type !== "object") {
      lines.push({ depth, key, comma, ...scalarLine(node) });
      return;
    }
    const size = entryCount(node);
    const open = node.type === "array" ? "[" : "{";
    if (size === 0) {
      lines.push({
        depth,
        key,
        comma,
        kind: "literal",
        text: `${open}${open === "[" ? "]" : "}"}`,
      });
      return;
    }
    stack.push({ node, next: 0, open: lines.length, comma });
    lines.push({ depth, key, comma: false, kind: "open", text: open, size });
  };

  emit(root, null, 0, false);
  while (stack.length > 0) {
    const frame = stack.at(-1) as LineFrame;
    const count = entryCount(frame.node);
    if (frame.next === count) {
      stack.pop();
      (lines[frame.open] as JsonLine).closeAt = lines.length;
      lines.push({
        depth: stack.length,
        key: null,
        kind: "close",
        text: frame.node.type === "array" ? "]" : "}",
        comma: frame.comma,
      });
      continue;
    }
    const index = frame.next;
    frame.next += 1;
    const depth = stack.length;
    const comma = index < count - 1;
    if (frame.node.type === "array") {
      emit(frame.node.items[index] as JsonNode, null, depth, comma);
    } else {
      const [key, child] = frame.node.entries[index] as [string, JsonNode];
      emit(child, key, depth, comma);
    }
  }
  return lines;
}

/** The lines on show when the lines at these indexes are folded. */
export function visibleLines(lines: JsonLine[], folded: ReadonlySet<number>): number[] {
  const out: number[] = [];
  for (let index = 0; index < lines.length;) {
    out.push(index);
    const line = lines[index] as JsonLine;
    if (line.kind === "open" && folded.has(index)) {
      index = (line.closeAt ?? index) + 1;
    } else {
      index += 1;
    }
  }
  return out;
}

const FOLD_ABOVE_LINES = 200;

/** A small value opens whole. A large one shows its first level: the rest expands on request. */
export function initialFolds(lines: JsonLine[]): Set<number> {
  const folded = new Set<number>();
  if (lines.length <= FOLD_ABOVE_LINES) {
    return folded;
  }
  lines.forEach((line, index) => {
    if (line.kind === "open" && line.depth >= 1) {
      folded.add(index);
    }
  });
  return folded;
}
