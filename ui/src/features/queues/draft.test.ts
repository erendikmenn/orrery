import { describe, expect, it } from "vitest";

import { queue, rubricItem } from "../../test/queue-fixtures.ts";
import { draftFromQueue, emptyDraft, newRubricRow, writeFromDraft } from "./draft.ts";
import { parseQueueSearch, parseQueuesSearch } from "./search.ts";
import { clockTime, isReserved } from "./view.ts";

describe("queue drafts", () => {
  it("starts from the contract's default reservation", () => {
    expect(emptyDraft().reservation_seconds).toBe("900");
  });

  it("refuses a reservation outside 1 to 86,400 whole seconds", () => {
    for (const text of ["", "0", "86401", "1.5", "soon"]) {
      const result = writeFromDraft({ ...emptyDraft(), name: "q", reservation_seconds: text });
      expect(result.ok).toBe(false);
    }
  });

  it("refuses a rubric row with no key, or a key used twice", () => {
    const first = { ...newRubricRow(), feedback_key: "q" };
    const twice = { ...newRubricRow(), feedback_key: "q" };
    const none = newRubricRow();
    const result = writeFromDraft({ ...emptyDraft(), name: "q", rubric: [first, twice, none] });
    expect(result).toEqual({
      ok: false,
      errors: {
        rubric: {
          [twice.row]: "This key is already in the rubric.",
          [none.row]: "Choose a feedback key.",
        },
      },
    });
  });

  it("round-trips what a queue stores, nulling empty text", () => {
    const stored = queue({
      description: "   ",
      rubric_instructions: "be fair",
      rubric_items: [rubricItem({ feedback_key: "q", score_descriptions: { "1": "best" } })],
      default_dataset_id: null,
      reservation_seconds: 60,
    });
    const result = writeFromDraft(draftFromQueue(stored));
    expect(result).toEqual({
      ok: true,
      write: {
        name: "support answers",
        description: null,
        rubric_instructions: "be fair",
        default_dataset_id: null,
        reservation_seconds: 60,
        rubric_items: [
          {
            feedback_key: "q",
            description: null,
            is_required: false,
            value_descriptions: undefined,
            score_descriptions: { "1": "best" },
          },
        ],
      },
    });
  });
});

describe("rubric text a row carries", () => {
  const draft = () =>
    draftFromQueue(
      queue({
        rubric_items: [
          rubricItem({
            feedback_key: "quality",
            value_descriptions: { good: "for quality" },
            score_descriptions: { "1": "best" },
          }),
        ],
      }),
    );

  it("goes with the row only while it names the same key", () => {
    const [row] = draft().rubric;
    const changed = writeFromDraft({
      ...draft(),
      rubric: [{ ...(row as NonNullable<typeof row>), feedback_key: "other" }],
    });
    expect(changed.ok && changed.write.rubric_items?.[0]).toEqual({
      feedback_key: "other",
      description: null,
      is_required: false,
    });
  });

  it("stays while the row keeps the key it was written for", () => {
    const result = writeFromDraft(draft());
    expect(result.ok && result.write.rubric_items?.[0]).toMatchObject({
      value_descriptions: { good: "for quality" },
      score_descriptions: { "1": "best" },
    });
  });
});

describe("search and view helpers", () => {
  it("keeps only a status the contract has", () => {
    expect(parseQueueSearch({ status: "skipped" })).toEqual({ status: "skipped" });
    expect(parseQueueSearch({ status: "stuck" })).toEqual({});
  });

  it("opens the form only for a real true", () => {
    expect(parseQueuesSearch({ create: "true" })).toEqual({ create: true });
    expect(parseQueuesSearch({ create: "1" })).toEqual({});
  });

  it("reads a reservation as held only until it ends", () => {
    expect(isReserved("2026-11-01T00:00:01Z", Date.parse("2026-11-01T00:00:00Z"))).toBe(true);
    expect(isReserved("2026-11-01T00:00:00Z", Date.parse("2026-11-01T00:00:00Z"))).toBe(false);
    expect(isReserved(null, 0)).toBe(false);
  });

  it("gives a clock time, and leaves what it cannot read alone", () => {
    expect(clockTime("2026-11-01T10:11:12Z")).toMatch(/^\d{2}:\d{2}:\d{2}$/);
    expect(clockTime("not a time")).toBe("not a time");
  });
});
