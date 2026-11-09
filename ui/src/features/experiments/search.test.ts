import { describe, expect, it } from "vitest";

import { parseExperimentsSearch } from "./search.ts";

describe("the experiments search params", () => {
  it("keeps a dataset", () => {
    expect(parseExperimentsSearch({ dataset: " d-1 " })).toEqual({ dataset: "d-1" });
  });

  it("drops what it does not understand", () => {
    expect(parseExperimentsSearch({ dataset: 7, other: "x" })).toEqual({});
    expect(parseExperimentsSearch({ dataset: "  " })).toEqual({});
  });
});
