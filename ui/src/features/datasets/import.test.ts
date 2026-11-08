import { describe, expect, it } from "vitest";

import { MAX_BATCH_BYTES, MAX_BATCH_EXAMPLES, planImport, planSummary } from "./import.ts";

const one = (n: number) => JSON.stringify({ inputs: { n } });

describe("planImport", () => {
  it("reads one object, an array, or JSONL", () => {
    expect(planImport('{"inputs":{"a":1}}')).toMatchObject({ ok: true, examples: 1 });
    expect(planImport('[{"inputs":{"a":1}},{"inputs":{"a":2}}]')).toMatchObject({
      ok: true,
      examples: 2,
    });
    expect(planImport('{"inputs":{"a":1}}\n\n{"inputs":{"a":2}}\n')).toMatchObject({
      ok: true,
      examples: 2,
    });
  });

  it("keeps each example's text as it was pasted", () => {
    const plan = planImport('{"inputs":{"big":12345678901234567890}}');
    expect(plan.ok && plan.batches[0]?.[0]).toBe('{"inputs":{"big":12345678901234567890}}');
  });

  it("splits at the example limit, and each batch is one version", () => {
    const text = Array.from({ length: MAX_BATCH_EXAMPLES + 1 }, (_, n) => one(n)).join("\n");
    const plan = planImport(text);
    expect(plan.ok && plan.batches.map((batch) => batch.length)).toEqual([MAX_BATCH_EXAMPLES, 1]);
  });

  it("keeps every batch under the size limit, separators and wrapper included", () => {
    const big = "x".repeat(600 * 1024);
    const text = Array.from({ length: 3 }, () => JSON.stringify({ inputs: { text: big } })).join(
      "\n",
    );
    const plan = planImport(text);
    expect(plan.ok && plan.batches.length).toBe(3);
    for (const batch of plan.ok ? plan.batches : []) {
      const body = `{"examples":[${batch.join(",")}]}`;
      expect(new TextEncoder().encode(body).length).toBeLessThan(MAX_BATCH_BYTES);
    }
  });

  it("counts the comma between two examples when it decides they fit", () => {
    const shell = JSON.stringify({ inputs: { t: "" } }).length;
    const wrapper = '{"examples":[]}'.length;
    const aLength = 500 * 1024;
    // Together with the comma the body is exactly the limit, which is not under it.
    const bLength = MAX_BATCH_BYTES - wrapper - 1 - aLength;
    const example = (length: number) =>
      JSON.stringify({ inputs: { t: "x".repeat(length - shell) } });

    const plan = planImport(`${example(aLength)}\n${example(bLength)}`);

    expect(plan.ok && plan.batches.length).toBe(2);
  });

  it("counts bytes, not characters", () => {
    const multibyte = "é".repeat(300 * 1024);
    const text = [multibyte, multibyte]
      .map((value) => JSON.stringify({ inputs: { value } }))
      .join("\n");
    const plan = planImport(text);
    expect(plan.ok && plan.batches.length).toBe(2);
  });

  it("refuses one example that is 1 MiB or larger", () => {
    const huge = JSON.stringify({ inputs: { text: "x".repeat(MAX_BATCH_BYTES) } });
    expect(planImport(huge)).toEqual({
      ok: false,
      error: "The example is 1 MiB or larger, so it cannot be added here.",
    });
  });

  it.each([
    ["  ", "Paste a JSON object"],
    ["[]", "There are no examples"],
    ["[1]", "Example 1 is not a JSON object."],
    ['[{"outputs":{}}]', "Example 1 has no inputs."],
    ['[{"inputs":1}]', "Example 1 has inputs that are not a JSON object."],
    ['{"inputs":{},"metadata":1}', "The example has metadata that is not a JSON object."],
    ['{"inputs":{},"splits":[]}', "The example has splits that are not a list of names."],
    ['{"inputs":{}}\n{"inputs":', "Line 2"],
    ['{"inputs":{}', "Line 1, column"],
  ])("refuses %j and says why", (text, reason) => {
    const plan = planImport(text);
    expect(plan.ok).toBe(false);
    expect(!plan.ok && plan.error).toContain(reason);
  });

  it("allows null outputs, and names the line of a JSONL error", () => {
    expect(planImport('{"inputs":{},"outputs":null}').ok).toBe(true);
    const plan = planImport('{"inputs":{}}\n{"inputs":1}');
    expect(!plan.ok && plan.error).toBe("Line 2 has inputs that are not a JSON object.");
  });
});

describe("planSummary", () => {
  it("says how many versions the examples make", () => {
    expect(planSummary(1, 1)).toBe("This adds 1 example and makes 1 new version.");
    expect(planSummary(3, 1)).toBe("This adds 3 examples and makes 1 new version.");
    expect(planSummary(2500, 3)).toBe(
      "This adds 2,500 examples in 3 batches, and makes 3 new versions.",
    );
  });
});
