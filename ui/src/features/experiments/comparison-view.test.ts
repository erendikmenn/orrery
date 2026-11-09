import { describe, expect, it } from "vitest";

import { comparisonRow, comparisonRun, EXPERIMENT_ID } from "../../test/experiment-fixtures.ts";
import {
  isWorse,
  numericScore,
  shownScore,
  sortField,
  sortedRows,
  worseThanBaseline,
} from "./comparison-view.ts";

const entry = (score: number | boolean | null) => [
  {
    feedback_id: "f",
    score,
    value: null,
    comment: null,
    truncated: false,
    source_run_id: null,
  },
];
const OTHER = "other";
const run = (score: number | boolean | null) =>
  comparisonRun({ feedback: { correct: entry(score) } });
const rowOf = (first: number | boolean | null, second: number | boolean | null) =>
  comparisonRow([run(first)], {
    results: { [EXPERIMENT_ID]: [run(first)], [OTHER]: [run(second)] },
  });

describe("a score's order", () => {
  it("reads a number as itself, a boolean as 1 or 0, and anything else as no order", () => {
    expect(numericScore(entry(0.5))).toBe(0.5);
    expect(numericScore(entry(true))).toBe(1);
    expect(numericScore(entry(false))).toBe(0);
    expect(numericScore(entry(null))).toBeNull();
    expect(numericScore([])).toBeNull();
    expect(numericScore(undefined)).toBeNull();
  });

  it("is worse below the baseline, or above it when lower is better, never without both", () => {
    expect(isWorse(0.5, 1, false)).toBe(true);
    expect(isWorse(1, 0.5, false)).toBe(false);
    expect(isWorse(1, 1, false)).toBe(false);
    expect(isWorse(1, 0.5, true)).toBe(true);
    expect(isWorse(null, 1, false)).toBe(false);
    expect(isWorse(1, null, false)).toBe(false);
  });

  it("never reads the baseline itself as worse", () => {
    const row = rowOf(0.5, 1);
    expect(worseThanBaseline(row, EXPERIMENT_ID, EXPERIMENT_ID, "correct", false)).toBe(false);
    expect(worseThanBaseline(rowOf(1, 0.5), EXPERIMENT_ID, OTHER, "correct", false)).toBe(true);
  });

  it("compares the first repetition's newest entry, which is what the cell shows", () => {
    const row = comparisonRow([], {
      results: {
        [EXPERIMENT_ID]: [
          comparisonRun({ feedback: { correct: [...entry(1), ...entry(0)] } }),
          comparisonRun({ feedback: { correct: entry(0) } }),
        ],
      },
    });
    expect(shownScore(row, EXPERIMENT_ID, "correct")).toBe(1);
    expect(shownScore(row, "none", "correct")).toBeNull();
  });
});

describe("sorting loaded rows", () => {
  const rows = [rowOf(1, 0.5), rowOf(1, null), rowOf(1, 0.25)];

  it("orders ascending and descending, with no score last either way", () => {
    const field = sortField(OTHER, "correct");
    expect(sortedRows(rows, field, "asc").map((row) => shownScore(row, OTHER, "correct"))).toEqual([
      0.25,
      0.5,
      null,
    ]);
    expect(sortedRows(rows, field, "desc").map((row) => shownScore(row, OTHER, "correct"))).toEqual(
      [0.5, 0.25, null],
    );
  });

  it("keeps a colon in a feedback key", () => {
    const row = comparisonRow([], {
      results: { [OTHER]: [comparisonRun({ feedback: { "a:b": entry(1) } })] },
    });
    expect(sortedRows([row], sortField(OTHER, "a:b"), "asc")).toEqual([row]);
  });
});
