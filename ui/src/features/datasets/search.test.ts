import { describe, expect, it } from "vitest";

import { isPinned, parseDatasetSearch, parseDatasetsSearch, parsePin, pinOf } from "./search.ts";

describe("parsePin", () => {
  it("takes a version, a tag or a time, one at a time", () => {
    expect(parsePin({ version: 7 })).toEqual({ version: 7 });
    expect(parsePin({ version: "7" })).toEqual({ version: 7 });
    expect(parsePin({ tag: "prod" })).toEqual({ tag: "prod" });
    expect(parsePin({ as_of: "2026-11-01T00:00:00Z" })).toEqual({ as_of: "2026-11-01T00:00:00Z" });
    expect(parsePin({ version: 7, tag: "prod", as_of: "2026-11-01T00:00:00Z" })).toEqual({
      version: 7,
    });
    expect(parsePin({ tag: "prod", as_of: "2026-11-01T00:00:00Z" })).toEqual({ tag: "prod" });
  });

  it.each([
    { version: 0 },
    { version: -1 },
    { version: "x" },
    { as_of: "not a time" },
    { tag: "  " },
  ])("drops %j", (raw) => {
    expect(parsePin(raw)).toEqual({});
  });
});

describe("parseDatasetSearch", () => {
  it("reads splits as a list, from an array or a single value", () => {
    expect(parseDatasetSearch({ split: ["base", "hard", "base"] })).toEqual({
      split: ["base", "hard"],
    });
    expect(parseDatasetSearch({ split: "base" })).toEqual({ split: ["base"] });
    expect(parseDatasetSearch({ split: [""] })).toEqual({});
  });

  it("keeps a pin next to splits", () => {
    expect(parseDatasetSearch({ version: 2, split: "a" })).toEqual({ version: 2, split: ["a"] });
  });
});

describe("parseDatasetsSearch", () => {
  it("keeps the words searched for", () => {
    expect(parseDatasetsSearch({ q: "gold" })).toEqual({ q: "gold" });
    expect(parseDatasetsSearch({ q: "   " })).toEqual({});
  });
});

describe("isPinned and pinOf", () => {
  it("tell a pinned read from one that follows the latest", () => {
    expect(isPinned({})).toBe(false);
    expect(isPinned({ tag: "a" })).toBe(true);
    expect(pinOf({ version: 3, split: ["base"] } as never)).toEqual({ version: 3 });
    expect(pinOf({ as_of: "t" })).toEqual({ as_of: "t" });
  });
});
