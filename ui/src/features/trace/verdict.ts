import type { components } from "../../api/schema.gen.ts";

type Feedback = components["schemas"]["Feedback"];

/** The key LangSmith's own tools use for "is it right": 1 is, 0 is not. */
export const VERDICT_KEY = "correctness";

/** The score from which an answer counts as wanted. */
export const WANTED_FROM = 0.5;

export type Verdict = {
  entry: Feedback;
  wanted: boolean;
  /** What the answer should have been, as the reader wrote it. */
  expected: string | null;
  why: string | null;
};

const asText = (value: unknown): string | null =>
  value === null || value === undefined
    ? null
    : typeof value === "string"
      ? value
      : JSON.stringify(value);

/**
 * What a person said of each step: the newest entry under the key that came from a screen.
 * An evaluator writes the same key from its own source, and that is its opinion, not theirs.
 */
export function verdictsOf(entries: Feedback[]): Map<string, Verdict> {
  const verdicts = new Map<string, Verdict>();
  for (const entry of entries) {
    const { run_id: runId, score } = entry;
    if (
      entry.key !== VERDICT_KEY ||
      entry.source_type !== "app" ||
      !runId ||
      score === null ||
      score === undefined
    ) {
      continue;
    }
    const known = verdicts.get(runId);
    if (known && known.entry.modified_at >= entry.modified_at) {
      continue;
    }
    verdicts.set(runId, {
      entry,
      wanted: Number(score) >= WANTED_FROM,
      expected: asText(entry.correction),
      why: entry.comment ?? null,
    });
  }
  return verdicts;
}
