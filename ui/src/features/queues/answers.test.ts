import { describe, expect, it } from "vitest";

import { feedbackConfig, rubricItem } from "../../test/queue-fixtures.ts";
import { scoresFrom } from "./answers.ts";
import { reviewerProblem } from "./reviewer.ts";

const configs = new Map([
  ["q", feedbackConfig("q", { type: "continuous", min: 0, max: 1 }).config],
  ["open", feedbackConfig("open", { type: "continuous", min: 2 }).config],
]);

describe("rubric answers", () => {
  it("skips an empty optional item", () => {
    expect(scoresFrom([rubricItem({ feedback_key: "q" })], configs, { q: "  " })).toEqual({
      ok: true,
      scores: [],
    });
  });

  it("refuses text where a number is asked", () => {
    expect(scoresFrom([rubricItem({ feedback_key: "q" })], configs, { q: "abc" })).toEqual({
      ok: false,
      errors: { q: "Enter a number." },
    });
  });

  it("says a one-sided range the way it is set", () => {
    expect(scoresFrom([rubricItem({ feedback_key: "open" })], configs, { open: "1" })).toEqual({
      ok: false,
      errors: { open: "Enter a number of 2 or more." },
    });
  });

  it("treats a key with no config as free text, as stored", () => {
    expect(
      scoresFrom([rubricItem({ feedback_key: "gone" })], configs, { gone: " spaced " }),
    ).toEqual({ ok: true, scores: [{ key: "gone", value: " spaced " }] });
  });

  it("refuses a number the browser could not read, optional or not", () => {
    const rubric = [rubricItem({ feedback_key: "q" })];
    expect(scoresFrom(rubric, configs, {}, new Set(["q"]))).toEqual({
      ok: false,
      errors: { q: "Enter a number." },
    });
    expect(scoresFrom(rubric, configs, {})).toEqual({ ok: true, scores: [] });
  });
});

describe("the reviewer's name", () => {
  it("counts a reviewer's name in bytes, not characters", () => {
    expect(reviewerProblem("é".repeat(128))).toBeNull();
    expect(reviewerProblem("é".repeat(129))).not.toBeNull();
  });
});
