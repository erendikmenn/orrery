/**
 * JSON as the viewer reads it: nodes with every number's source text, and pretty lines.
 * `JSON.parse` would round a payload number (ADR 0024), so payloads are read with the
 * tokenizer of json-text.ts and shaped here. docs/ui.md section 4.7.
 */

import { parseJsonText } from "./json-text.ts";

export type JsonNode =
  | { type: "null" }
  | { type: "boolean"; value: boolean }
  | { type: "number"; raw: string }
  | { type: "string"; value: string }
  | { type: "array"; items: JsonNode[] }
  | { type: "object"; entries: [string, JsonNode][] };

export { JsonTextError as JsonSyntaxError } from "./json-text.ts";

type TextNode = ReturnType<typeof parseJsonText>;

const scalarNode = (
  text: string,
  node: Exclude<TextNode, { kind: "object" | "array" }>,
): JsonNode => {
  switch (node.kind) {
    case "string":
      return { type: "string", value: JSON.parse(text.slice(node.start, node.end)) as string };
    case "number":
      return { type: "number", raw: text.slice(node.start, node.end) };
    case "true":
      return { type: "boolean", value: true };
    case "false":
      return { type: "boolean", value: false };
    case "null":
      return { type: "null" };
  }
};

type ConvertFrame =
  | { source: Extract<TextNode, { kind: "array" }>; target: JsonNode[]; next: number }
  | { source: Extract<TextNode, { kind: "object" }>; target: [string, JsonNode][]; next: number };

/** The positional nodes of the tokenizer as this shape, without recursion. */
function fromText(text: string, root: TextNode): JsonNode {
  const shell = (node: TextNode): { node: JsonNode; frame?: ConvertFrame } => {
    if (node.kind === "array") {
      const items: JsonNode[] = [];
      return { node: { type: "array", items }, frame: { source: node, target: items, next: 0 } };
    }
    if (node.kind === "object") {
      const entries: [string, JsonNode][] = [];
      return {
        node: { type: "object", entries },
        frame: { source: node, target: entries, next: 0 },
      };
    }
    return { node: scalarNode(text, node) };
  };

  const top = shell(root);
  const stack = top.frame ? [top.frame] : [];
  while (stack.length > 0) {
    const frame = stack.at(-1) as ConvertFrame;
    if ("items" in frame.source) {
      const item = frame.source.items[frame.next];
      if (item === undefined) {
        stack.pop();
        continue;
      }
      frame.next += 1;
      const child = shell(item);
      (frame.target as JsonNode[]).push(child.node);
      if (child.frame) {
        stack.push(child.frame);
      }
    } else {
      const member = frame.source.members[frame.next];
      if (member === undefined) {
        stack.pop();
        continue;
      }
      frame.next += 1;
      const child = shell(member.value);
      (frame.target as [string, JsonNode][]).push([member.key, child.node]);
      if (child.frame) {
        stack.push(child.frame);
      }
    }
  }
  return top.node;
}

/**
 * Parses strict JSON (RFC 8259) with the tokenizer of json-text.ts: the only one in the UI.
 * Depth is not limited here: a payload is shown as it was stored, at whatever depth, and
 * the tokenizer does not recurse. Numbers keep their source text. A key that repeats stays
 * in the order it came, because what was sent is what is shown.
 */
export function parseJson(text: string): JsonNode {
  return fromText(text, parseJsonText(text, Number.POSITIVE_INFINITY));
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
