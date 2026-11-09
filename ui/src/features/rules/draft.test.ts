import { describe, expect, it } from "vitest";

import { parseExact } from "../../api/json-text.ts";
import { bodyText } from "../../api/json-text.ts";
import { rule } from "../../test/evaluator-fixtures.ts";
import type { RunFilter } from "../traces/search.ts";
import { draftFromRule, emptyDraft, fieldsFromFilter, writeFromDraft } from "./draft.ts";
import type { Rule } from "./queries.ts";

describe("reading a stored filter into the fields", () => {
  it("reads what the panel writes", () => {
    const filter: RunFilter = {
      op: "and",
      filters: [
        { op: "eq", field: "status", value: "error" },
        { op: "eq", field: "run_type", value: "llm" },
        { op: "gte", field: "latency_ms", value: 1500 },
        { op: "lte", field: "total_cost", value: 0.5 },
        { op: "has_tag", tag: "prod" },
        { op: "metadata", key: "team", value: "search" },
        { op: "feedback", key: "correct", score_op: "gte", score: 0.5 },
      ],
    };
    expect(fieldsFromFilter(filter)).toEqual({
      status: "error",
      run_type: "llm",
      latency_min: 1.5,
      cost_max: 0.5,
      tag: "prod",
      metadata_key: "team",
      metadata_value: "search",
      feedback_key: "correct",
      feedback_min: 0.5,
    });
  });

  it("reads a single condition without an and around it", () => {
    expect(fieldsFromFilter({ op: "eq", field: "run_type", value: "llm" })).toEqual({
      run_type: "llm",
    });
  });

  it("reads a latency whose milliseconds are not a whole multiple of seconds", () => {
    expect(fieldsFromFilter({ op: "gte", field: "latency_ms", value: 70 })).toEqual({
      latency_min: 0.07,
    });
  });

  it("does not depend on the order of a condition's keys", () => {
    const stored = { value: "error", field: "status", op: "eq" } as RunFilter;
    expect(fieldsFromFilter(stored)).toEqual({ status: "error" });
  });

  it.each<[string, RunFilter]>([
    ["an or", { op: "or", filters: [{ op: "has_tag", tag: "a" }] }],
    ["a not", { op: "not", filter: { op: "has_tag", tag: "a" } }],
    ["is_root", { op: "eq", field: "is_root", value: true }],
    [
      "two statuses",
      {
        op: "and",
        filters: [
          { op: "eq", field: "status", value: "error" },
          { op: "eq", field: "status", value: "success" },
        ],
      },
    ],
    ["a neq", { op: "neq", field: "status", value: "error" }],
    ["a metadata value of nothing", { op: "metadata", key: "k", value: "" }],
    ["a blank tag", { op: "has_tag", tag: " " }],
    ["a tag holding a line break", { op: "has_tag", tag: "a\nb" }],
    ["a number the fields refuse", { op: "gte", field: "total_tokens", value: -1 }],
    ["a score below", { op: "feedback", key: "k", score_op: "lte", score: 1 }],
    ["a feedback value", { op: "feedback", key: "k", value_op: "eq", value: "x" }],
    [
      "conditions out of the panel's order",
      {
        op: "and",
        filters: [
          { op: "has_tag", tag: "a" },
          { op: "eq", field: "run_type", value: "llm" },
        ],
      },
    ],
  ])("leaves %s to the stored view", (_name, filter) => {
    expect(fieldsFromFilter(filter)).toBeNull();
  });
});

const exactRule = (text: string) => parseExact<Rule>(text);

describe("starting the form from a rule", () => {
  it("shows a filter the fields can hold in the fields", () => {
    const draft = draftFromRule(
      exactRule(JSON.stringify(rule({ filter: { op: "has_tag", tag: "prod" } }))),
    );
    expect(draft.filter).toEqual({ tag: "prod" });
    expect(draft.stored_filter).toBeNull();
  });

  it("keeps a filter the fields cannot hold, with its text as stored", () => {
    const draft = draftFromRule(
      exactRule(
        JSON.stringify(rule({ filter: null })).replace(
          '"filter":null',
          '"filter":{"op":"or","filters":[{"op":"has_tag","tag":"a"}]}',
        ),
      ),
    );
    expect(draft.stored_filter).toBe('{"op":"or","filters":[{"op":"has_tag","tag":"a"}]}');
  });

  it("keeps a number that JSON.parse would round, by its text", () => {
    const text = JSON.stringify(rule({ filter: null })).replace(
      '"filter":null',
      '"filter":{"op":"gte","field":"total_tokens","value":12345678901234567890}',
    );
    const draft = draftFromRule(exactRule(text));
    expect(draft.stored_filter).toContain("12345678901234567890");
    const result = writeFromDraft(
      { ...draft, evaluator_id: "e", project_id: "p", target_kind: "project" },
      {},
    );
    expect(result.ok).toBe(true);
    expect(bodyText(result.ok ? result.write.filter : undefined)).toContain("12345678901234567890");
  });

  it("keeps a dataset rule's pick when an edit starts", () => {
    const draft = draftFromRule(
      exactRule(JSON.stringify(rule({ target_kind: "dataset", dataset_id: "d-1" }))),
    );
    expect(draft.target_kind).toBe("dataset");
    expect(draft.dataset_id).toBe("d-1");
  });

  it("puts an experiment's project under the experiment", () => {
    const draft = draftFromRule(
      exactRule(JSON.stringify(rule({ target_kind: "experiment", project_id: "exp-1" }))),
    );
    expect(draft.experiment_id).toBe("exp-1");
    expect(draft.project_id).toBe("");
  });
});

describe("writing a rule", () => {
  const filled = { ...emptyDraft("e-1"), name: " n ", project_id: "p-1" };

  it("sends null for no filter, which the contract reads as root runs only", () => {
    const result = writeFromDraft(filled, {});
    expect(result).toMatchObject({ ok: true, write: { filter: null, name: "n" } });
  });

  it("sends an experiment's id as the project", () => {
    const result = writeFromDraft(
      { ...filled, target_kind: "experiment", experiment_id: "x-1" },
      {},
    );
    expect(result).toMatchObject({ ok: true, write: { project_id: "x-1", dataset_id: null } });
  });

  it("sends a dataset and no project", () => {
    const result = writeFromDraft({ ...filled, target_kind: "dataset", dataset_id: "d-1" }, {});
    expect(result).toMatchObject({ ok: true, write: { project_id: null, dataset_id: "d-1" } });
  });

  it("asks for the picks that were not made", () => {
    const result = writeFromDraft(emptyDraft(), {});
    expect(result).toMatchObject({
      ok: false,
      errors: { evaluator_id: "Choose an evaluator.", project_id: "Choose a project." },
    });
  });

  it("refuses an empty sampling rate or grace, rather than sending the default", () => {
    const result = writeFromDraft({ ...filled, sampling_rate: " ", grace_seconds: "" }, {});
    expect(result).toMatchObject({
      ok: false,
      errors: { sampling_rate: "Enter a number.", grace_seconds: "Enter a number." },
    });
  });

  it("refuses a sampling rate that is no number and a grace that is not whole", () => {
    const result = writeFromDraft({ ...filled, sampling_rate: "half", grace_seconds: "1.5" }, {});
    expect(result).toMatchObject({
      ok: false,
      errors: { sampling_rate: "Must be a number.", grace_seconds: "Must be a whole number." },
    });
  });
});
