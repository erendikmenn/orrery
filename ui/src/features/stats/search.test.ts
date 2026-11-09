import { describe, expect, it } from "vitest";

import {
  type StatsSearch,
  allowedIntervals,
  chooseInterval,
  intervalToKeep,
  parseStatsSearch,
} from "./search.ts";

describe("the search params", () => {
  it("drop what is unknown and keep what is valid", () => {
    expect(parseStatsSearch({ interval: "2w", root_only: "yes", range: "9y" })).toEqual({
      range: undefined,
      from: undefined,
      to: undefined,
      interval: undefined,
      root_only: undefined,
    });
    expect(parseStatsSearch({ interval: "5m", root_only: "false" }).interval).toBe("5m");
    expect(parseStatsSearch({ interval: "5m", root_only: "false" }).root_only).toBe(false);
    expect(parseStatsSearch({ root_only: false }).root_only).toBe(false);
  });

  it("keep from and to only for a custom range", () => {
    const parsed = parseStatsSearch({ range: "7d", from: "2026-01-01", to: "2026-01-02" });
    expect(parsed.from).toBeUndefined();
    expect(parsed.to).toBeUndefined();
  });
});

describe("the default interval", () => {
  it("goes to the shorter interval on a tie", () => {
    // 60 h is 240 buckets of 15 min and 60 of 1 h, each a factor of two from 120.
    expect(
      chooseInterval({
        range: "custom",
        from: "2026-11-01T00:00:00.000Z",
        to: "2026-11-03T12:00:00.000Z",
      }),
    ).toBe("15m");
  });

  it("is the one closest to 120 buckets", () => {
    expect(chooseInterval({ range: "1h" })).toBe("1m");
    expect(chooseInterval({})).toBe("15m");
    expect(chooseInterval({ range: "7d" })).toBe("1h");
    expect(chooseInterval({ range: "30d" })).toBe("6h");
  });
});

describe("the selector", () => {
  it("hides intervals that would pass 2,000 buckets, counting a range off the boundary", () => {
    expect(allowedIntervals({})).toEqual(["1m", "5m", "15m", "1h", "6h", "1d"]);
    expect(allowedIntervals({ range: "7d" })).toEqual(["15m", "1h", "6h", "1d"]);
    expect(allowedIntervals({ range: "30d" })).toEqual(["1h", "6h", "1d"]);
    // Exactly 2,000 minutes of span may touch 2,001 buckets, so 1m is out.
    const span = 2000 * 60_000;
    const search: StatsSearch = {
      range: "custom",
      from: "2026-11-01T00:00:30.000Z",
      to: new Date(Date.parse("2026-11-01T00:00:30.000Z") + span).toISOString(),
    };
    expect(allowedIntervals(search)).not.toContain("1m");
  });

  it("falls back to the default for an interval this range cannot read", () => {
    expect(chooseInterval({ range: "30d", interval: "1m" })).toBe("6h");
  });

  it("finds no interval for a range too long even for one day", () => {
    const search: StatsSearch = {
      range: "custom",
      from: "2010-01-01T00:00:00.000Z",
      to: "2020-01-01T00:00:00.000Z",
    };
    expect(allowedIntervals(search)).toEqual([]);
    expect(chooseInterval(search)).toBeNull();
  });

  it("leaves an unusable custom range to the server", () => {
    const search: StatsSearch = { range: "custom", from: "soon", to: "later" };
    expect(allowedIntervals(search)).toContain("1h");
    expect(chooseInterval(search)).toBe("1h");
  });

  it("keeps out of the URL an interval the range would pick by itself", () => {
    expect(intervalToKeep({}, "15m")).toBeUndefined();
    expect(intervalToKeep({}, "1h")).toBe("1h");
    expect(intervalToKeep({ interval: "1h" }, "15m")).toBeUndefined();
  });
});
