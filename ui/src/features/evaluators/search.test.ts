import { describe, expect, it } from "vitest";

import { parseEvaluatorSearch } from "./search.ts";

describe("parseEvaluatorSearch", () => {
  it("reads a revision number, whether the URL gave it as a number or as text", () => {
    expect(parseEvaluatorSearch({ revision: 2 })).toEqual({ revision: 2 });
    expect(parseEvaluatorSearch({ revision: "2" })).toEqual({ revision: 2 });
  });

  it("names no revision for anything else", () => {
    for (const revision of [0, -1, 1.5, "x", "", null, undefined, {}]) {
      expect(parseEvaluatorSearch({ revision })).toEqual({});
    }
  });
});
