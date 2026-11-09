import { describe, expect, it } from "vitest";

import { emptyDraft, writeFromDraft } from "./draft.ts";

const filled = () => ({
  ...emptyDraft("d-1"),
  credential_id: "c-1",
  model: "gpt-4o-mini",
  messages: [{ rowId: 1, role: "user" as const, content: "{{ inputs.q }}" }],
});

describe("the body of a new experiment", () => {
  it("sends the fields, and leaves out what was not chosen", () => {
    const result = writeFromDraft(filled());
    expect(result).toEqual({
      ok: true,
      write: {
        dataset_id: "d-1",
        target: {
          kind: "chat_completion",
          provider_credential_id: "c-1",
          model: "gpt-4o-mini",
          messages: [{ role: "user", content: "{{ inputs.q }}" }],
        },
        evaluator_ids: [],
        repetitions: 1,
        max_concurrency: 10,
      },
    });
  });

  it("sends a version as a number and a tag as text, and neither for Latest", () => {
    const write = (version: string) => {
      const result = writeFromDraft({ ...filled(), version });
      return result.ok ? result.write : null;
    };
    expect(write("version:3")).toMatchObject({ dataset_version: 3 });
    expect(write("tag:prod")).toMatchObject({ dataset_tag: "prod" });
    expect(write("")).not.toHaveProperty("dataset_version");
    expect(write("")).not.toHaveProperty("dataset_tag");
  });

  it("sends the optional numbers, a name and splits when given", () => {
    const result = writeFromDraft({
      ...filled(),
      name: " mine ",
      splits: ["hard"],
      temperature: "0.5",
      max_tokens: "20",
    });
    expect(result).toMatchObject({
      ok: true,
      write: {
        name: "mine",
        splits: ["hard"],
        target: { temperature: 0.5, max_tokens: 20 },
      },
    });
  });

  it("asks for the picks not made", () => {
    expect(writeFromDraft(emptyDraft())).toEqual({
      ok: false,
      errors: {
        dataset_id: "Choose a dataset.",
        "target.provider_credential_id": "Choose a credential.",
      },
    });
  });

  it("refuses an empty count rather than sending the contract's default", () => {
    expect(writeFromDraft({ ...filled(), repetitions: " " })).toMatchObject({
      ok: false,
      errors: { repetitions: "Enter a whole number." },
    });
    expect(writeFromDraft({ ...filled(), max_concurrency: "" })).toMatchObject({
      ok: false,
      errors: { max_concurrency: "Enter a whole number." },
    });
  });

  it("refuses text that is no number, and a fraction for a count", () => {
    expect(writeFromDraft({ ...filled(), temperature: "warm" })).toMatchObject({
      ok: false,
      errors: { "target.temperature": "Must be a number." },
    });
    expect(writeFromDraft({ ...filled(), repetitions: "1.5" })).toMatchObject({
      ok: false,
      errors: { repetitions: "Must be a whole number." },
    });
  });
});
