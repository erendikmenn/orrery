import { describe, expect, it } from "vitest";

import {
  formatBytes,
  formatCost,
  formatDuration,
  formatRate,
  formatRelative,
  formatTokens,
  formatUntil,
} from "./format.ts";

describe("formatDuration", () => {
  it("shows seconds with two decimals", () => {
    expect(formatDuration(8420)).toBe("8.42 s");
    expect(formatDuration(620)).toBe("0.62 s");
    expect(formatDuration(3_600_000)).toBe("3,600.00 s");
  });

  it("keeps null apart from zero", () => {
    expect(formatDuration(null)).toBe("-");
    expect(formatDuration(undefined)).toBe("-");
    expect(formatDuration(0)).toBe("0.00 s");
  });

  it("does not round a real duration down to zero", () => {
    expect(formatDuration(3)).toBe("<0.01 s");
  });
});

describe("formatTokens", () => {
  it("groups thousands", () => {
    expect(formatTokens(3118)).toBe("3,118");
  });

  it("keeps null apart from zero", () => {
    expect(formatTokens(null)).toBe("-");
    expect(formatTokens(0)).toBe("0");
  });
});

describe("formatCost", () => {
  it("shows dollars with four decimals", () => {
    expect(formatCost(0.0021)).toBe("$0.0021");
    expect(formatCost(1.5)).toBe("$1.5000");
  });

  it("keeps null, which means unknown, apart from zero", () => {
    expect(formatCost(null)).toBe("-");
    expect(formatCost(0)).toBe("$0.0000");
  });

  it("does not round a real cost down to zero", () => {
    expect(formatCost(0.00001)).toBe("<$0.0001");
  });
});

describe("formatRate", () => {
  it("shows a fraction as a percentage with one decimal", () => {
    expect(formatRate(0.042)).toBe("4.2%");
    expect(formatRate(1)).toBe("100.0%");
  });

  it("keeps null apart from zero", () => {
    expect(formatRate(null)).toBe("-");
    expect(formatRate(0)).toBe("0.0%");
  });

  it("does not round a real rate down to zero", () => {
    expect(formatRate(0.0001)).toBe("<0.1%");
  });
});

describe("formatBytes", () => {
  it("states a size in the largest sensible unit", () => {
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(92_160)).toBe("90.0 KB");
    expect(formatBytes(5_242_880)).toBe("5.0 MB");
    expect(formatBytes(2_147_483_648)).toBe("2.0 GB");
  });

  it("says nothing it does not know", () => {
    expect(formatBytes(null)).toBe("-");
  });
});

describe("formatRelative", () => {
  const now = Date.parse("2026-11-07T12:00:00Z");

  it("says how long ago, in the largest unit that fits", () => {
    expect(formatRelative("2026-11-07T11:59:40Z", now)).toBe("just now");
    expect(formatRelative("2026-11-07T11:57:59.123456Z", now)).toBe("2 min ago");
    expect(formatRelative("2026-11-07T09:00:00Z", now)).toBe("3 h ago");
    expect(formatRelative("2026-11-02T12:00:00Z", now)).toBe("5 d ago");
  });

  it("does not claim a time for a value it cannot read", () => {
    expect(formatRelative("not a time", now)).toBe("-");
  });
});

describe("formatUntil", () => {
  const now = Date.parse("2026-11-07T12:00:00Z");

  it("says how far ahead, in the largest unit that fits", () => {
    expect(formatUntil("2026-11-07T12:00:40Z", now)).toBe("in under a minute");
    expect(formatUntil("2026-11-07T12:05:30Z", now)).toBe("in 5 min");
    expect(formatUntil("2026-11-07T15:00:00Z", now)).toBe("in 3 h");
    expect(formatUntil("2026-11-09T13:00:00Z", now)).toBe("in 2 d");
  });

  it("reads a time already past as how long ago it was", () => {
    expect(formatUntil("2026-11-07T11:57:59Z", now)).toBe("2 min ago");
    expect(formatUntil("not a time", now)).toBe("-");
  });
});
