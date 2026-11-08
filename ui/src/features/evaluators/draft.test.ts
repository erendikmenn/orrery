import { describe, expect, it } from "vitest";

import { parseExact } from "../../api/json-text.ts";
import type { components } from "../../api/schema.gen.ts";
import { codeEvaluator, judge } from "../../test/evaluator-fixtures.ts";
import { draftFromEvaluator, emptyDraft, newMessage, writeFromDraft } from "./draft.ts";

type Evaluator = components["schemas"]["Evaluator"];
const exact = (evaluator: Evaluator) => parseExact<Evaluator>(JSON.stringify(evaluator));

function filled() {
  const draft = emptyDraft();
  draft.name = " accuracy ";
  draft.judge.messages = [newMessage("user", "{{inputs.q}}")];
  draft.judge.model = "m";
  draft.judge.provider_credential_id = "cred";
  return draft;
}

describe("writeFromDraft", () => {
  it("sends only the fields of the kind, and leaves the optional ones out when empty", () => {
    const result = writeFromDraft(filled());
    if (!result.ok) {
      throw new Error("expected a write");
    }
    expect(result.write.name).toBe("accuracy");
    expect(result.write.description).toBeNull();
    expect(result.write.feedback_keys).toBeUndefined();
    const config = result.write.config as Record<string, unknown>;
    expect(config.temperature).toBeUndefined();
    expect(config.max_tokens).toBeUndefined();
    expect(config.comment_field).toBeUndefined();
    expect(config.response_format).toBe("json_schema");
  });

  it("refuses an output schema that is not a JSON object, before any request", () => {
    const draft = filled();
    draft.judge.output_schema = "[1,";
    expect(writeFromDraft(draft)).toMatchObject({
      ok: false,
      errors: { "config.output_schema": expect.any(String) },
    });
    draft.judge.output_schema = "[]";
    expect(writeFromDraft(draft).ok).toBe(false);
  });

  it("refuses numbers it cannot send, and whole-number fields that are not whole", () => {
    const draft = filled();
    draft.judge.temperature = "warm";
    draft.judge.max_tokens = "1.5";
    expect(writeFromDraft(draft)).toMatchObject({
      ok: false,
      errors: {
        "config.temperature": expect.stringMatching(/number/),
        "config.max_tokens": expect.stringMatching(/whole/),
      },
    });
  });

  it("splits code feedback keys on commas and new lines", () => {
    const draft = emptyDraft();
    draft.kind = "code";
    draft.name = "c";
    draft.code.source = "def evaluate(run, example): pass";
    draft.code.feedback_keys = "a, b\nc,";
    expect(writeFromDraft(draft)).toMatchObject({
      ok: true,
      write: { feedback_keys: ["a", "b", "c"] },
    });
    expect(writeFromDraft(draft)).not.toHaveProperty(
      "write.provider_credential_id",
      expect.anything(),
    );
  });
});

describe("a stored feedback key with a separator in it", () => {
  const stored = (keys: string[]) => {
    const draft = draftFromEvaluator(exact(codeEvaluator({ feedback_keys: keys })));
    if (draft === null) {
      throw new Error("expected a draft");
    }
    return draft;
  };

  it("stays whole through an edit that did not touch the keys", () => {
    for (const keys of [["a,b", "c"], ["only,one"], ["x\ny", " z ", "q"]]) {
      expect(writeFromDraft(stored(keys))).toMatchObject({
        ok: true,
        write: { feedback_keys: keys },
      });
    }
  });

  it("stays whole beside a key added after it, and the longest one wins", () => {
    const draft = stored(["a,b,c", "a,b", "d"]);
    draft.code.feedback_keys = `${draft.code.feedback_keys}, e`;
    expect(writeFromDraft(draft)).toMatchObject({
      ok: true,
      write: { feedback_keys: ["a,b,c", "a,b", "d", "e"] },
    });
  });

  it("splits when the person rewrote it with a separator", () => {
    const draft = stored(["a,b", "c"]);
    draft.code.feedback_keys = "a, b, c";
    expect(writeFromDraft(draft)).toMatchObject({
      ok: true,
      write: { feedback_keys: ["a", "b", "c"] },
    });
  });
});

describe("draftFromEvaluator", () => {
  it("keeps a stored output schema's text, digits and key order", () => {
    const text = JSON.stringify({ ...judge(), name: "n" }).replace(
      '"output_schema":{"type":"object","properties":{"correct":{"type":"boolean","description":"Whether it is correct"},"reason":{"type":"string"}}}',
      '"output_schema":{"type":"object","properties":{"z":{"type":"number","maximum":1.10},"a":{"type":"string"}}}',
    );
    const draft = draftFromEvaluator(parseExact<Evaluator>(text));
    const schema = draft?.judge.output_schema ?? "";
    expect(schema).toContain("1.10");
    expect(schema.indexOf('"z"')).toBeLessThan(schema.indexOf('"a"'));
  });

  it("starts a code form from a stored evaluator", () => {
    const draft = draftFromEvaluator(exact(codeEvaluator()));
    expect(draft?.kind).toBe("code");
    expect(draft?.code.feedback_keys).toBe("words");
    expect(draft?.code.timeout_seconds).toBe("30");
  });

  it("has no form for a kind it does not know", () => {
    const decision = { ...judge(), kind: "decision" as never };
    expect(draftFromEvaluator(exact(decision))).toBeNull();
  });
});
