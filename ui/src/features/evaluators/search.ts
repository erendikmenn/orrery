/** The search params of the evaluator screen. docs/ui.md section 7.10. */

export type EvaluatorSearch = {
  /** An earlier revision being read. Absent reads the current one. */
  revision?: number;
};

/** A hand-edited URL can hold anything: only a whole number from 1 names a revision. */
export function parseEvaluatorSearch(raw: Record<string, unknown>): EvaluatorSearch {
  const value = typeof raw.revision === "string" ? Number(raw.revision) : raw.revision;
  return typeof value === "number" && Number.isInteger(value) && value >= 1
    ? { revision: value }
    : {};
}
