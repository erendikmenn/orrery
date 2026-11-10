import { MISSING } from "../../design/format.ts";
import type { ComparisonFeedback, Experiment } from "./queries.ts";

/** The word for where an experiment stands, and whether it needs a look. */
export function experimentState(experiment: Experiment): { word: string; attention: boolean } {
  const { progress } = experiment;
  if (progress?.stop_reason === "dataset_deleted") {
    return { word: "dataset deleted", attention: true };
  }
  if (progress?.state === "cancelled") {
    return { word: "cancelled", attention: false };
  }
  return { word: experiment.status, attention: false };
}

/** Only orrery's runner can be cancelled, and only while it runs: docs/ui.md section 7.12. */
export const canCancel = (experiment: Experiment): boolean =>
  experiment.runner === "orrery" && experiment.progress?.state === "running";

/**
 * Only orrery's runner can be retried, and not once cancelled or once its dataset is
 * deleted: the server answers 409 for both (docs/ui.md section 7.12), so Retry is hidden.
 * `stop_reason` names only a deletion that stopped a running experiment, so one that had
 * already ended is known by its dataset's 404, which the caller passes as `datasetGone`.
 */
export const canRetry = (experiment: Experiment, datasetGone: boolean): boolean =>
  !datasetGone &&
  experiment.runner === "orrery" &&
  experiment.progress !== null &&
  experiment.progress !== undefined &&
  experiment.progress.state !== "cancelled" &&
  experiment.progress.stop_reason !== "dataset_deleted";

/** `4.2%` of a rate from 0 to 1. Null means no runs, which is not 0. */
export function formatRate(rate: number | null | undefined): string {
  return rate === null || rate === undefined ? MISSING : `${(rate * 100).toFixed(1)}%`;
}

/** An average score: three decimals at most, no trailing zeros. */
export function formatScore(score: number | null | undefined): string {
  return score === null || score === undefined ? MISSING : String(Number(score.toFixed(3)));
}

/** The feedback keys with the most entries over these experiments, most first. */
export function topFeedbackKeys(experiments: Experiment[], limit: number): string[] {
  const entries = new Map<string, number>();
  for (const experiment of experiments) {
    for (const [key, stats] of Object.entries(experiment.aggregates.feedback_stats)) {
      entries.set(key, (entries.get(key) ?? 0) + stats.n);
    }
  }
  return [...entries]
    .sort((left, right) => right[1] - left[1] || (left[0] < right[0] ? -1 : 1))
    .slice(0, limit)
    .map(([key]) => key);
}

/** The most of a preview a table cell holds. The table cuts it further by its width. */
const PREVIEW_CHARS = 200;
export const shortened = (text: string): string =>
  text.length > PREVIEW_CHARS ? `${text.slice(0, PREVIEW_CHARS)} ...` : text;

/** What one key's newest feedback on a run reads as. */
export function feedbackText(entries: ComparisonFeedback[] | undefined): string {
  const newest = entries?.[0];
  if (newest === undefined) {
    return MISSING;
  }
  if (typeof newest.score === "number") {
    return formatScore(newest.score);
  }
  if (typeof newest.score === "boolean") {
    return String(newest.score);
  }
  const { value } = newest;
  return typeof value === "string" || typeof value === "number" || typeof value === "boolean"
    ? String(value)
    : MISSING;
}
