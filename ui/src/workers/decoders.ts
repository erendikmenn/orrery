import {
  type JsonLine,
  type JsonNode,
  parseJson,
  prettyLines,
  toPlain,
} from "../api/json-lossless.ts";
import type { components } from "../api/schema.gen.ts";
import { type TraceModel, prepareTrace } from "../features/trace/trace-model.ts";

type RunDetail = components["schemas"]["RunDetail"];
type Feedback = components["schemas"]["Feedback"];
export type PayloadField = components["schemas"]["PayloadFieldName"];

/** One payload of a run: complete, or a preview of a value the blob store holds. */
export type PayloadSource =
  | { kind: "inline"; lines: JsonLine[]; value: JsonNode }
  | { kind: "offloaded"; preview: string | null; sizeBytes: number | null };

type PlainFields = Omit<RunDetail, PayloadField | "usage_details" | "attributes">;

/** A run as the panel reads it. Payload values kept every number's source text. */
export type DecodedRun = PlainFields & {
  payloads: Partial<Record<PayloadField, PayloadSource>>;
  /** Inline `extra.metadata`, in full. Null when it is offloaded or absent. */
  metadataLines: JsonLine[] | null;
  /** The run's own usage, never rolled up. */
  usageLines: JsonLine[] | null;
  attributeLines: JsonLine[] | null;
};

const PAYLOAD_FIELDS: readonly PayloadField[] = [
  "inputs",
  "outputs",
  "error",
  "events",
  "extra",
  "serialized",
];

function entriesOf(node: JsonNode): [string, JsonNode][] {
  return node.type === "object" ? node.entries : [];
}

function decodePayload(node: JsonNode): PayloadSource | undefined {
  if (node.type !== "object") {
    return undefined;
  }
  const fields = new Map(node.entries);
  const value = fields.get("value");
  if (value !== undefined) {
    return { kind: "inline", value, lines: prettyLines(value) };
  }
  const offloaded = fields.get("offloaded");
  if (offloaded?.type === "boolean" && offloaded.value) {
    const preview = fields.get("preview");
    const size = fields.get("size_bytes");
    return {
      kind: "offloaded",
      preview: preview?.type === "string" ? preview.value : null,
      sizeBytes: size?.type === "number" ? Number(size.raw) : null,
    };
  }
  return undefined;
}

const nullable = (node: JsonNode | undefined): JsonLine[] | null =>
  node === undefined || node.type === "null" ? null : prettyLines(node);

/** The text of an error payload: a JSON string reads as its text. */
export function errorText(source: PayloadSource | undefined): string | null {
  if (source?.kind !== "inline") {
    return null;
  }
  if (source.value.type === "string") {
    return source.value.value;
  }
  return source.value.type === "null"
    ? null
    : source.lines.map((line) => "  ".repeat(line.depth) + line.text).join("\n");
}

/** The body of getRun. */
export function decodeRun(text: string): DecodedRun {
  const entries = entriesOf(parseJson(text));
  const fields = new Map(entries);
  const plain: Record<string, unknown> = {};
  for (const [key, value] of entries) {
    if (
      !PAYLOAD_FIELDS.includes(key as PayloadField) &&
      key !== "usage_details" &&
      key !== "attributes"
    ) {
      plain[key] = toPlain(value);
    }
  }
  const payloads: DecodedRun["payloads"] = {};
  for (const name of PAYLOAD_FIELDS) {
    const node = fields.get(name);
    const payload = node === undefined ? undefined : decodePayload(node);
    if (payload) {
      payloads[name] = payload;
    }
  }
  const extra = payloads.extra;
  const metadata =
    extra?.kind === "inline" ? new Map(entriesOf(extra.value)).get("metadata") : undefined;
  return {
    ...(plain as PlainFields),
    payloads,
    metadataLines: nullable(metadata),
    usageLines: nullable(fields.get("usage_details")),
    attributeLines: nullable(fields.get("attributes")),
  };
}

/** The body of getRunPayload: the JSON value itself. */
export function decodeFullPayload(text: string): JsonLine[] {
  return prettyLines(parseJson(text));
}

/** The body of getTrace. */
export function decodeTrace(text: string): TraceModel {
  return prepareTrace(JSON.parse(text) as components["schemas"]["TraceTree"]);
}

/** One feedback entry as read now, with `value` and `correction` as sent: numbers stay exact. */
export type DecodedFeedback = {
  entry: Feedback;
  valueLines?: JsonLine[];
  correctionLines?: JsonLine[];
};

const linesOf = (root: JsonNode, name: string): JsonLine[] | undefined => {
  const node = root.type === "object" ? root.entries.find(([key]) => key === name)?.[1] : undefined;
  return node === undefined || node.type === "null" ? undefined : prettyLines(node);
};

export function decodeFeedback(text: string): DecodedFeedback {
  const root = parseJson(text);
  return {
    entry: toPlain(root) as Feedback,
    valueLines: linesOf(root, "value"),
    correctionLines: linesOf(root, "correction"),
  };
}
