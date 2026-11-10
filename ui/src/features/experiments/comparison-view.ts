import type { ComparisonFeedback, ComparisonRow, ComparisonRun, Experiment } from "./queries.ts";

/** Every feedback key of these experiments: their aggregates' and `evaluator_keys`. */
export function experimentKeys(experiments: Experiment[]): string[] {
  const keys = experiments.flatMap((experiment) => [
    ...Object.keys(experiment.aggregates.feedback_stats),
    ...experiment.evaluator_keys,
  ]);
  return [...new Set(keys)];
}

/** What a score compares as. A boolean counts as 1 or 0. Anything else has no order. */
export function numericScore(entries: ComparisonFeedback[] | undefined): number | null {
  const score = entries?.[0]?.score;
  if (typeof score === "number") {
    return score;
  }
  if (typeof score === "boolean") {
    return score ? 1 : 0;
  }
  return null;
}

const firstRun = (row: ComparisonRow, experimentId: string): ComparisonRun | undefined =>
  row.results[experimentId]?.[0];

/** The score a row's cell shows for an experiment: its first repetition's newest entry. */
export const shownScore = (row: ComparisonRow, experimentId: string, key: string): number | null =>
  numericScore(firstRun(row, experimentId)?.feedback[key]);

export function isWorse(
  score: number | null,
  baseline: number | null,
  lowerIsBetter: boolean,
): boolean {
  if (score === null || baseline === null) {
    return false;
  }
  return lowerIsBetter ? score > baseline : score < baseline;
}

/** Whether this experiment's shown score reads worse than the baseline's. */
export function worseThanBaseline(
  row: ComparisonRow,
  baselineId: string,
  experimentId: string,
  key: string,
  lowerIsBetter: boolean,
): boolean {
  if (experimentId === baselineId) {
    return false;
  }
  return isWorse(
    shownScore(row, experimentId, key),
    shownScore(row, baselineId, key),
    lowerIsBetter,
  );
}

/** A truncated entry whose value was left out has nothing to show until it is loaded. */
export function hasTruncated(runs: ComparisonRun[]): boolean {
  return runs.some((run) =>
    Object.values(run.feedback).some((entries) => entries.some((entry) => entry.truncated)),
  );
}

const SEPARATOR = ":";

export const sortField = (experimentId: string, key: string): string =>
  `${experimentId}${SEPARATOR}${key}`;

/** The loaded rows sorted by one score column, those without a score last. Stable. */
export function sortedRows(
  rows: ComparisonRow[],
  field: string,
  direction: "asc" | "desc",
): ComparisonRow[] {
  const at = field.indexOf(SEPARATOR);
  const experimentId = field.slice(0, at);
  const key = field.slice(at + 1);
  const sign = direction === "asc" ? 1 : -1;
  return [...rows].sort((left, right) => {
    const a = shownScore(left, experimentId, key);
    const b = shownScore(right, experimentId, key);
    if (a === null || b === null) {
      return a === b ? 0 : a === null ? 1 : -1;
    }
    return (a - b) * sign;
  });
}
