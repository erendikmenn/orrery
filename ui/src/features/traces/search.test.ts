import { describe, expect, it } from "vitest";

import {
  buildFilter,
  endsAtNow,
  isNarrowed,
  panelFilterCount,
  parseTracesSearch,
  timeWindow,
  withoutFilters,
} from "./search.ts";
import { pollInterval } from "./use-runs.ts";

describe("parseTracesSearch", () => {
  it("keeps what it understands", () => {
    expect(
      parseTracesSearch({
        view: "runs",
        q: "refund",
        errors: true,
        range: "7d",
        sort: "latency_ms",
        dir: "asc",
        status: "error",
        latency_min: 2,
        tag: "beta",
      }),
    ).toEqual({
      view: "runs",
      q: "refund",
      errors: true,
      range: "7d",
      sort: "latency_ms",
      dir: "asc",
      status: "error",
      latency_min: 2,
      tag: "beta",
    });
  });

  it("drops what a hand-edited URL got wrong", () => {
    expect(
      parseTracesSearch({
        view: "nonsense",
        errors: "maybe",
        range: "9y",
        sort: "tags",
        dir: "sideways",
        status: "lost",
        latency_min: "fast",
        tokens_max: Number.NaN,
        q: "   ",
        other: 1,
      }),
    ).toEqual({});
  });

  it("reads numbers that arrive as text", () => {
    expect(parseTracesSearch({ tokens_min: "12" })).toEqual({ tokens_min: 12 });
  });

  it("keeps text that looks like a number, as text", () => {
    expect(parseTracesSearch({ q: 48213, tag: 7 })).toEqual({ q: "48213", tag: "7" });
  });

  it("keeps a negative feedback score, which is a score", () => {
    expect(parseTracesSearch({ feedback_min: -1 })).toEqual({ feedback_min: -1 });
  });

  it("leaves defaults out, so links stay short", () => {
    expect(parseTracesSearch({ range: "24h", sort: "start_time" })).toEqual({});
  });

  it("keeps from and to only for a custom range", () => {
    const from = "2026-11-01T00:00:00.000Z";
    const to = "2026-11-02T00:00:00.000Z";

    expect(parseTracesSearch({ range: "7d", from, to })).toEqual({ range: "7d" });
    expect(parseTracesSearch({ range: "custom", from, to })).toEqual({ range: "custom", from, to });
  });
});

describe("buildFilter", () => {
  it("is null when nothing is asked for", () => {
    expect(buildFilter({})).toBeNull();
  });

  it("is the one filter when there is one", () => {
    expect(buildFilter({ errors: true })).toEqual({ op: "eq", field: "status", value: "error" });
  });

  it("joins several with and", () => {
    expect(buildFilter({ errors: true, tag: "beta" })).toEqual({
      op: "and",
      filters: [
        { op: "eq", field: "status", value: "error" },
        { op: "has_tag", tag: "beta" },
      ],
    });
  });

  it("turns seconds into the contract's milliseconds", () => {
    expect(buildFilter({ latency_min: 2.5 })).toEqual({
      op: "gte",
      field: "latency_ms",
      value: 2500,
    });
  });

  it("keeps a limit of zero, which is a value", () => {
    expect(buildFilter({ tokens_max: 0 })).toEqual({ op: "lte", field: "total_tokens", value: 0 });
  });

  it("covers every control of the panel", () => {
    const filter = buildFilter({
      run_type: "llm",
      status: "success",
      latency_min: 1,
      latency_max: 2,
      tokens_min: 3,
      tokens_max: 4,
      cost_min: 0.5,
      cost_max: 0.6,
      tag: "beta",
      metadata_key: "user",
      metadata_value: "u2",
      feedback_key: "correctness",
      feedback_min: 0.5,
    });

    expect(filter).toEqual({
      op: "and",
      filters: [
        { op: "eq", field: "status", value: "success" },
        { op: "eq", field: "run_type", value: "llm" },
        { op: "gte", field: "latency_ms", value: 1000 },
        { op: "lte", field: "latency_ms", value: 2000 },
        { op: "gte", field: "total_tokens", value: 3 },
        { op: "lte", field: "total_tokens", value: 4 },
        { op: "gte", field: "total_cost", value: 0.5 },
        { op: "lte", field: "total_cost", value: 0.6 },
        { op: "has_tag", tag: "beta" },
        { op: "metadata", key: "user", value: "u2" },
        { op: "feedback", key: "correctness", score_op: "gte", score: 0.5 },
      ],
    });
  });

  it("asks only for a key when no value or score is given", () => {
    expect(buildFilter({ metadata_key: "user" })).toEqual({
      op: "metadata",
      key: "user",
      value: undefined,
    });
    expect(buildFilter({ feedback_key: "correctness" })).toEqual({
      op: "feedback",
      key: "correctness",
    });
  });
});

describe("what narrows the rows", () => {
  it("counts the controls of the panel, not the toggles", () => {
    expect(panelFilterCount({ errors: true, q: "x", tag: "a", tokens_min: 0 })).toBe(2);
  });

  it("includes search and the toggle, but not the range", () => {
    expect(isNarrowed({ q: "x" })).toBe(true);
    expect(isNarrowed({ errors: true })).toBe(true);
    expect(isNarrowed({ range: "7d", view: "runs" })).toBe(false);
  });

  it("is removed by withoutFilters, which keeps the view, range and sort", () => {
    expect(
      withoutFilters({
        view: "runs",
        range: "7d",
        sort: "name",
        dir: "asc",
        q: "x",
        errors: true,
        tag: "a",
      }),
    ).toEqual({ view: "runs", range: "7d", sort: "name", dir: "asc" });
  });
});

describe("timeWindow", () => {
  const now = Date.parse("2026-11-07T12:00:00.000Z");

  it("defaults to the last 24 hours, ending at now", () => {
    expect(timeWindow({}, now)).toEqual({
      from: "2026-11-06T12:00:00.000Z",
      to: "2026-11-07T12:00:00.000Z",
    });
  });

  it("follows a preset", () => {
    expect(timeWindow({ range: "1h" }, now).from).toBe("2026-11-07T11:00:00.000Z");
    expect(timeWindow({ range: "7d" }, now).from).toBe("2026-10-31T12:00:00.000Z");
    expect(timeWindow({ range: "30d" }, now).from).toBe("2026-10-08T12:00:00.000Z");
  });

  it("uses a custom range as given", () => {
    const window = { from: "2026-11-01T00:00:00Z", to: "2026-11-02T00:00:00Z" };

    expect(timeWindow({ range: "custom", ...window }, now)).toEqual(window);
  });

  it("falls back to the default for a custom range without its ends", () => {
    expect(timeWindow({ range: "custom" }, now).from).toBe("2026-11-06T12:00:00.000Z");
  });
});

describe("a latency in seconds", () => {
  it("becomes whole milliseconds, without the noise of binary fractions", () => {
    expect(buildFilter({ latency_min: 0.07 })).toEqual({
      op: "gte",
      field: "latency_ms",
      value: 70,
    });
  });
});

describe("polling", () => {
  it("runs every five seconds while one page is loaded and the range ends at now", () => {
    expect(endsAtNow({})).toBe(true);
    expect(pollInterval(1, {})).toBe(5000);
  });

  it("stops once a second page is loaded, so rows do not move", () => {
    expect(pollInterval(2, {})).toBe(false);
  });

  it("stops for a range in the past", () => {
    expect(pollInterval(1, { range: "custom" })).toBe(false);
  });

  it("waits for the first page", () => {
    expect(pollInterval(0, {})).toBe(false);
  });
});

describe("what the Filters button counts", () => {
  it("counts a value only when it builds a filter", () => {
    expect(panelFilterCount({ metadata_value: "x" })).toBe(0);
    expect(panelFilterCount({ feedback_min: 1 })).toBe(0);
    expect(panelFilterCount({ metadata_key: "k", metadata_value: "x" })).toBe(2);
    expect(panelFilterCount({ feedback_key: "k", feedback_min: 1 })).toBe(2);
  });

  it("agrees with isNarrowed", () => {
    const orphans = { metadata_value: "x", feedback_min: 1 };

    expect(panelFilterCount(orphans)).toBe(0);
    expect(isNarrowed(orphans)).toBe(false);
  });
});
