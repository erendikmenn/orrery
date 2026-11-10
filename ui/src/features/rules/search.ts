/** The search params of the Rules list: whether the form is open, and for which evaluator. */
export type RulesSearch = { create?: true; evaluator?: string };

/** A hand-edited URL can hold anything: what is not understood is dropped. */
export function parseRulesSearch(raw: Record<string, unknown>): RulesSearch {
  const evaluator = typeof raw.evaluator === "string" ? raw.evaluator.trim() : "";
  return {
    ...(raw.create === true || raw.create === "true" ? { create: true as const } : {}),
    ...(evaluator === "" ? {} : { evaluator }),
  };
}
