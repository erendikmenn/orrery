import type { FeedbackConfig, RubricItem, Submission } from "./queries.ts";

type ConfigBody = FeedbackConfig["config"];
type Score = NonNullable<Submission["scores"]>[number];

/** How a rubric item is answered. A key with no config, or a new type, is free text. */
export type AnswerKind = "continuous" | "categorical" | "text";

export function answerKind(config: ConfigBody | undefined): AnswerKind {
  return config?.type === "continuous" || config?.type === "categorical" ? config.type : "text";
}

/** What was typed or picked, per feedback key. */
export type Answers = Record<string, string>;

export type ScoresResult =
  { ok: true; scores: Score[] } | { ok: false; errors: Record<string, string> };

function continuousProblem(config: ConfigBody, number: number): string | null {
  if (!Number.isFinite(number)) {
    return "Enter a number.";
  }
  const min = config.min ?? null;
  const max = config.max ?? null;
  if (min !== null && number < min) {
    return max === null
      ? `Enter a number of ${min} or more.`
      : `Enter a number from ${min} to ${max}.`;
  }
  if (max !== null && number > max) {
    return min === null
      ? `Enter a number of ${max} or less.`
      : `Enter a number from ${min} to ${max}.`;
  }
  return null;
}

/** The scores of a completed review, or what must be fixed first, per feedback key. */
export function scoresFrom(
  rubric: RubricItem[],
  configs: Map<string, ConfigBody>,
  answers: Answers,
  /**
   * Keys whose number input holds text it cannot read. The browser reports those as empty,
   * so without this a half-typed number on an optional key would be dropped silently.
   */
  unreadableNumbers: ReadonlySet<string> = new Set(),
): ScoresResult {
  const scores: Score[] = [];
  const errors: Record<string, string> = {};
  for (const item of rubric) {
    const key = item.feedback_key;
    if (unreadableNumbers.has(key)) {
      errors[key] = "Enter a number.";
      continue;
    }
    const answer = (answers[key] ?? "").trim();
    if (answer === "") {
      if (item.is_required) {
        errors[key] = "This item needs an answer.";
      }
      continue;
    }
    const config = configs.get(key);
    const kind = answerKind(config);
    if (kind === "text") {
      scores.push({ key, value: answers[key] });
      continue;
    }
    const number = Number(answer);
    const problem = kind === "continuous" ? continuousProblem(config as ConfigBody, number) : null;
    if (problem !== null) {
      errors[key] = problem;
    } else {
      scores.push({ key, score: number });
    }
  }
  return Object.keys(errors).length > 0 ? { ok: false, errors } : { ok: true, scores };
}
