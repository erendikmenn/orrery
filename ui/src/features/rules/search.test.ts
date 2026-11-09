import { describe, expect, it } from "vitest";

import { parseRulesSearch } from "./search.ts";

describe("the Rules search params", () => {
  it("reads an open form and its evaluator", () => {
    expect(parseRulesSearch({ create: "true", evaluator: "e-1" })).toEqual({
      create: true,
      evaluator: "e-1",
    });
  });

  it("drops what it does not understand", () => {
    expect(parseRulesSearch({ create: "no", evaluator: 3 })).toEqual({});
  });
});
