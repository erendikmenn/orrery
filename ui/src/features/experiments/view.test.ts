import { describe, expect, it } from "vitest";

import {
  aggregates,
  progress,
  runnerExperiment,
  sdkExperiment,
} from "../../test/experiment-fixtures.ts";
import { experimentPollInterval, resultLines } from "./queries.ts";
import { ApiError } from "../../api/errors.ts";
import { comparisonRow, comparisonRun, EXPERIMENT_ID } from "../../test/experiment-fixtures.ts";
import {
  canCancel,
  canRetry,
  experimentState,
  feedbackText,
  formatRate,
  formatScore,
  topFeedbackKeys,
} from "./view.ts";

describe("what an experiment's state reads as", () => {
  it("is its status, for the SDK's and for a running one", () => {
    expect(experimentState(sdkExperiment())).toEqual({ word: "finished", attention: false });
    expect(experimentState(runnerExperiment())).toEqual({ word: "running", attention: false });
  });

  it("says cancelled, which status alone cannot", () => {
    const cancelled = runnerExperiment({
      status: "finished",
      progress: progress({ state: "cancelled" }),
    });
    expect(experimentState(cancelled)).toEqual({ word: "cancelled", attention: false });
  });

  it("calls attention to a deleted dataset", () => {
    const stopped = runnerExperiment({
      status: "finished",
      progress: progress({ state: "finished", stop_reason: "dataset_deleted" }),
    });
    expect(experimentState(stopped)).toEqual({ word: "dataset deleted", attention: true });
  });
});

describe("which actions an experiment offers", () => {
  it("offers neither to the SDK's", () => {
    expect(canCancel(sdkExperiment({ status: "running" }))).toBe(false);
    expect(canRetry(sdkExperiment(), false)).toBe(false);
  });

  it("offers both while it runs", () => {
    expect(canCancel(runnerExperiment())).toBe(true);
    expect(canRetry(runnerExperiment(), false)).toBe(true);
  });

  it("offers only retry once finished", () => {
    const finished = runnerExperiment({
      status: "finished",
      progress: progress({ state: "finished" }),
    });
    expect(canCancel(finished)).toBe(false);
    expect(canRetry(finished, false)).toBe(true);
    // Deleted after it ended: stop_reason stays null, only the dataset's 404 says so.
    expect(canRetry(finished, true)).toBe(false);
  });

  it("offers neither once cancelled", () => {
    const cancelled = runnerExperiment({
      status: "finished",
      progress: progress({ state: "cancelled" }),
    });
    expect(canCancel(cancelled)).toBe(false);
    expect(canRetry(cancelled, false)).toBe(false);
    const datasetGone = runnerExperiment({
      status: "finished",
      progress: progress({ state: "finished", stop_reason: "dataset_deleted" }),
    });
    expect(canRetry(datasetGone, false)).toBe(false);
  });
});

describe("the polling of an experiment", () => {
  it("runs every 5 s while it is running", () => {
    expect(experimentPollInterval(runnerExperiment())).toBe(5000);
  });

  it("stops once finished, and before the first answer", () => {
    expect(experimentPollInterval(sdkExperiment())).toBe(false);
    expect(experimentPollInterval(undefined)).toBe(false);
  });

  it("stops on a failure that retrying cannot help, and goes on through one it can", () => {
    const gone = new ApiError(404, "not_found", "gone");
    const broken = new ApiError(500, "internal", "broken");
    expect(experimentPollInterval(runnerExperiment(), gone)).toBe(false);
    expect(experimentPollInterval(runnerExperiment(), broken)).toBe(5000);
  });
});

describe("the lines of the results table", () => {
  it("makes a line per repetition", () => {
    const row = comparisonRow([comparisonRun({ run_id: "a" }), comparisonRun({ run_id: "b" })]);
    expect(
      resultLines([row], EXPERIMENT_ID).map((line) => [line.id, line.repetition, line.repetitions]),
    ).toEqual([
      ["a", 1, 2],
      ["b", 2, 2],
    ]);
  });

  it("keeps an example without a run", () => {
    const lines = resultLines([comparisonRow([])], EXPERIMENT_ID);
    expect(lines).toHaveLength(1);
    expect(lines[0]?.run).toBeNull();
  });
});

describe("the formats of this screen", () => {
  it("never draws an unknown as 0", () => {
    expect(formatRate(null)).toBe("-");
    expect(formatScore(null)).toBe("-");
  });

  it("writes a rate and a score", () => {
    expect(formatRate(0.25)).toBe("25.0%");
    expect(formatScore(0.87654)).toBe("0.877");
    expect(formatScore(1)).toBe("1");
  });
});

describe("the top feedback keys", () => {
  it("takes those with the most entries over the experiments", () => {
    const first = sdkExperiment({
      aggregates: aggregates({
        feedback_stats: { rare: { n: 1 }, common: { n: 3 } },
      }),
    });
    const second = sdkExperiment({
      aggregates: aggregates({ feedback_stats: { common: { n: 1 }, next: { n: 2 } } }),
    });
    expect(topFeedbackKeys([first, second], 2)).toEqual(["common", "next"]);
  });
});

describe("what a run's feedback reads as", () => {
  const entry = (fields: object) => ({
    feedback_id: "f",
    score: null,
    value: null,
    comment: null,
    truncated: false,
    source_run_id: null,
    ...fields,
  });

  it("reads a score, a boolean or a value, the newest first", () => {
    expect(feedbackText([entry({ score: 0.5 }), entry({ score: 1 })])).toBe("0.5");
    expect(feedbackText([entry({ score: true })])).toBe("true");
    expect(feedbackText([entry({ value: "good" })])).toBe("good");
  });

  it("leaves what it cannot show as missing", () => {
    expect(feedbackText(undefined)).toBe("-");
    expect(feedbackText([entry({ value: { nested: 1 } })])).toBe("-");
  });
});
