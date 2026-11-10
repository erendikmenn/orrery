import { describe, expect, it } from "vitest";

import type { components } from "../../api/schema.gen.ts";
import { axisTicks, barPath, formatBucketStart, linePaths, scaleTop } from "./stats-model.ts";

type StatsBucket = components["schemas"]["StatsBucket"];

const bucket = (start: string): StatsBucket => ({
  start,
  run_count: 0,
  error_count: 0,
  rootless_trace_count: 0,
  rootless_error_trace_count: 0,
});

describe("the marks", () => {
  it("scales zeros flat and ignores null", () => {
    expect(scaleTop([null, 0, undefined])).toBe(1);
    expect(scaleTop([null, 3, 7])).toBe(7);
  });

  it("draws no bar for zero or null, and gives a small value a visible height", () => {
    expect(barPath([0, null], 100)).toBe("");
    const path = barPath([1], 1000);
    // height 2 of 100, the minimum, not 0.1.
    expect(path).toBe("M0.1 100V98H0.9V100Z");
  });

  it("breaks the line at a null, and never draws it as 0", () => {
    const { line, dots } = linePaths([1, 2, null, 4, 5], 5);
    expect(line).toBe("M0.5 80.8L1.5 61.6M3.5 23.2L4.5 4");
    expect(dots).toBe("");
    expect(line).not.toContain(" 100");
  });

  it("shows a point with a gap on both sides as a dot", () => {
    expect(linePaths([null, 3, null], 3)).toEqual({ line: "", dots: "M1.5 4h0" });
  });

  it("keeps a zero as a value on the baseline", () => {
    expect(linePaths([0, 1], 1).line).toBe("M0.5 100L1.5 4");
  });
});

describe("the time axis", () => {
  it("marks both edges and the quarters of the range, ending at the end of the last bucket", () => {
    const buckets = Array.from({ length: 8 }, (_, index) =>
      bucket(new Date(Date.UTC(2026, 10, 7, index)).toISOString()),
    );
    const ticks = axisTicks(buckets, "1h");
    expect(ticks.map((tick) => tick.percent)).toEqual([0, 25, 50, 75, 100]);
    expect(ticks[0]?.edge).toBe("start");
    expect(ticks[4]?.edge).toBe("end");
    expect(ticks[0]?.label).toBe(
      new Intl.DateTimeFormat("en-GB", {
        hour: "2-digit",
        minute: "2-digit",
        hourCycle: "h23",
      }).format(Date.UTC(2026, 10, 7, 0)),
    );
    expect(ticks[4]?.label).toBe(
      new Intl.DateTimeFormat("en-GB", {
        hour: "2-digit",
        minute: "2-digit",
        hourCycle: "h23",
      }).format(Date.UTC(2026, 10, 7, 8)),
    );
  });

  it.each([1, 2, 3])("gives %i buckets ticks at distinct places, edges first", (count) => {
    const buckets = Array.from({ length: count }, (_, index) =>
      bucket(new Date(Date.UTC(2026, 10, 7, index)).toISOString()),
    );
    const ticks = axisTicks(buckets, "1h");
    const places = ticks.map((tick) => tick.percent);
    expect(new Set(places).size).toBe(places.length);
    expect(places[0]).toBe(0);
    expect(places.at(-1)).toBe(100);
    expect(ticks[0]?.edge).toBe("start");
    expect(ticks.at(-1)?.edge).toBe("end");
    // The end is always shown: at phone width only the minor quarters are hidden.
    expect(ticks.filter((tick) => tick.edge !== null).every((tick) => !tick.minor)).toBe(true);
  });

  it("keeps the middle before a quarter when two would share a place", () => {
    const buckets = Array.from({ length: 2 }, (_, index) =>
      bucket(new Date(Date.UTC(2026, 10, 7, index)).toISOString()),
    );
    const ticks = axisTicks(buckets, "1h");
    expect(ticks.map((tick) => tick.percent)).toEqual([0, 50, 100]);
    expect(ticks[1]?.minor).toBe(false);
  });

  it("names days once the range passes two days", () => {
    const buckets = Array.from({ length: 4 }, (_, index) =>
      bucket(new Date(Date.UTC(2026, 10, 7 + index)).toISOString()),
    );
    expect(axisTicks(buckets, "1d")[0]?.label).toMatch(/^[A-Z][a-z]{2} \d+$/);
  });

  it("has no ticks without buckets, and no bucket start breaks the readout", () => {
    expect(axisTicks([], "1h")).toEqual([]);
    expect(formatBucketStart("nonsense")).toBe("nonsense");
  });
});
