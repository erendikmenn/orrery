import { describe, expect, it } from "vitest";

import {
  joinIds,
  joinKeys,
  parseComparisonSearch,
  parseExperimentsSearch,
  splitIds,
  splitKeys,
} from "./search.ts";

describe("the experiments search params", () => {
  it("keeps a dataset", () => {
    expect(parseExperimentsSearch({ dataset: " d-1 " })).toEqual({ dataset: "d-1" });
  });

  it("drops what it does not understand", () => {
    expect(parseExperimentsSearch({ dataset: 7, other: "x" })).toEqual({});
    expect(parseExperimentsSearch({ dataset: "  " })).toEqual({});
  });
});

describe("the comparison's search params", () => {
  it("keeps both lists as text and drops what is not understood", () => {
    expect(parseComparisonSearch({ ids: "a,b", keys: "x" })).toEqual({ ids: "a,b", keys: "x" });
    expect(parseComparisonSearch({ ids: {}, keys: "  " })).toEqual({});
    expect(parseComparisonSearch({ keys: 1 })).toEqual({ keys: "1" });
    expect(parseComparisonSearch({ ids: true })).toEqual({ ids: "true" });
  });

  it("splits ids once each, in order", () => {
    expect(splitIds(" a, b ,a,,c")).toEqual(["a", "b", "c"]);
    expect(splitIds(undefined)).toEqual([]);
    expect(joinIds([])).toBeUndefined();
    expect(joinIds(["a", "b"])).toBe("a,b");
  });

  it("round-trips a key holding a comma or a colon", () => {
    expect(splitKeys(joinKeys(["a,b", "c:d", "plain"]))).toEqual(["a,b", "c:d", "plain"]);
    expect(joinKeys([])).toBeUndefined();
  });

  it("reads a malformed escape as the key that was typed", () => {
    expect(splitKeys("%zz")).toEqual(["%zz"]);
  });
});
