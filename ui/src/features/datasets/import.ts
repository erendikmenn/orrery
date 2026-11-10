import { JsonTextError, type JsonNode, parseJsonText, sourceOf } from "../../api/json-text.ts";

/** What one create may carry. docs/ui.md section 7.9. */
export const MAX_BATCH_EXAMPLES = 1000;
/** A batch is under 1 MiB, the limit of a JSON body. */
export const MAX_BATCH_BYTES = 1024 * 1024;
const BODY_WRAPPER_BYTES = '{"examples":[]}'.length;

const encoder = new TextEncoder();

export type ImportPlan =
  { ok: true; examples: number; batches: string[][] } | { ok: false; error: string };

/** The problem with one example, or null. */
function exampleError(node: JsonNode): string | null {
  if (node.kind !== "object") {
    return "is not a JSON object";
  }
  let inputs: JsonNode | undefined;
  for (const { key, value } of node.members) {
    if (key === "inputs") {
      inputs = value;
    } else if ((key === "outputs" || key === "metadata") && value.kind !== "object") {
      if (!(key === "outputs" && value.kind === "null")) {
        return `has ${key} that is not a JSON object`;
      }
    } else if (key === "splits") {
      const names = value.kind === "array" ? value.items : null;
      if (names === null || names.length === 0 || names.some((name) => name.kind !== "string")) {
        return "has splits that are not a list of names";
      }
    }
  }
  if (inputs === undefined) {
    return "has no inputs";
  }
  return inputs.kind === "object" ? null : "has inputs that are not a JSON object";
}

/** Each example's text with where it came from, or why the text cannot be read. */
function readExamples(
  text: string,
): { items: { node: JsonNode; text: string; at: string }[] } | { error: string } {
  const trimmed = text.trim();
  try {
    const root = parseJsonText(trimmed);
    if (root.kind === "array") {
      return {
        items: root.items.map((node, index) => ({
          node,
          text: trimmed,
          at: `Example ${index + 1}`,
        })),
      };
    }
    return { items: [{ node: root, text: trimmed, at: "The example" }] };
  } catch (firstError) {
    if (!(firstError instanceof JsonTextError)) {
      throw firstError;
    }
    const lines = text.split("\n");
    const items: { node: JsonNode; text: string; at: string }[] = [];
    if (lines.filter((line) => line.trim() !== "").length < 2) {
      return { error: firstError.message };
    }
    for (const [index, line] of lines.entries()) {
      const lineText = line.trim();
      if (lineText === "") {
        continue;
      }
      try {
        items.push({ node: parseJsonText(lineText), text: lineText, at: `Line ${index + 1}` });
      } catch (error) {
        if (error instanceof JsonTextError) {
          return { error: `Line ${index + 1}, column ${error.column}: ${reasonOf(error)}` };
        }
        throw error;
      }
    }
    return { items };
  }
}

const reasonOf = (error: JsonTextError): string =>
  error.message.replace(/^Line \d+, column \d+: /, "");

/**
 * Reads pasted JSON or JSONL and groups it into batches of at most 1,000 examples and
 * under 1 MiB, as sent. Each batch makes one dataset version.
 */
export function planImport(text: string): ImportPlan {
  if (text.trim() === "") {
    return { ok: false, error: "Paste a JSON object, a JSON array, or one object per line." };
  }
  const read = readExamples(text);
  if ("error" in read) {
    return { ok: false, error: read.error };
  }
  if (read.items.length === 0) {
    return { ok: false, error: "There are no examples in this text." };
  }

  const batches: string[][] = [];
  let batch: string[] = [];
  let batchBytes = BODY_WRAPPER_BYTES;
  for (const item of read.items) {
    const problem = exampleError(item.node);
    if (problem !== null) {
      return { ok: false, error: `${item.at} ${problem}.` };
    }
    const exact = sourceOf(item.text, item.node);
    const bytes = encoder.encode(exact).length;
    if (BODY_WRAPPER_BYTES + bytes >= MAX_BATCH_BYTES) {
      return { ok: false, error: `${item.at} is 1 MiB or larger, so it cannot be added here.` };
    }
    const separator = batch.length > 0 ? 1 : 0;
    if (batch.length === MAX_BATCH_EXAMPLES || batchBytes + separator + bytes >= MAX_BATCH_BYTES) {
      batches.push(batch);
      batch = [];
      batchBytes = BODY_WRAPPER_BYTES;
    }
    if (batch.length > 0) {
      batchBytes += 1;
    }
    batch.push(exact);
    batchBytes += bytes;
  }
  batches.push(batch);
  return { ok: true, examples: read.items.length, batches };
}

/** What the form says the import will do. */
export function planSummary(examples: number, versions: number): string {
  const count = examples.toLocaleString("en-US");
  const noun = examples === 1 ? "example" : "examples";
  return versions === 1
    ? `This adds ${count} ${noun} and makes 1 new version.`
    : `This adds ${count} ${noun} in ${versions.toLocaleString("en-US")} batches, and makes ${versions.toLocaleString("en-US")} new versions.`;
}
