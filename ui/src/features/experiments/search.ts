/** The search params of the Experiments list and of a new experiment: which dataset. */
export type ExperimentsSearch = { dataset?: string };

/** A hand-edited URL can hold anything: what is not understood is dropped. */
export function parseExperimentsSearch(raw: Record<string, unknown>): ExperimentsSearch {
  const dataset = typeof raw.dataset === "string" ? raw.dataset.trim() : "";
  return dataset === "" ? {} : { dataset };
}
