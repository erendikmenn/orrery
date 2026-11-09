/** The search params of the Experiments list and of a new experiment: which dataset. */
export type ExperimentsSearch = { dataset?: string };

/** A hand-edited URL can hold anything: what is not understood is dropped. */
export function parseExperimentsSearch(raw: Record<string, unknown>): ExperimentsSearch {
  const dataset = typeof raw.dataset === "string" ? raw.dataset.trim() : "";
  return dataset === "" ? {} : { dataset };
}

/** Docs/ui.md section 7.13: at most this many experiments side by side. */
export const MAX_COMPARED = 10;

/** The search params of the comparison: both lists are comma-separated in the URL. */
export type ComparisonSearch = { ids?: string; keys?: string };

/** A key or id can look like a number or a boolean, which the router has parsed. */
const listText = (value: unknown): string =>
  typeof value === "string"
    ? value.trim()
    : typeof value === "number" || typeof value === "boolean"
      ? String(value)
      : "";

/** A hand-edited URL can hold anything: what is not understood is dropped. */
export function parseComparisonSearch(raw: Record<string, unknown>): ComparisonSearch {
  const ids = listText(raw.ids);
  const keys = listText(raw.keys);
  return { ...(ids === "" ? {} : { ids }), ...(keys === "" ? {} : { keys }) };
}

const unique = (items: string[]): string[] => [
  ...new Set(items.map((item) => item.trim()).filter((item) => item !== "")),
];

export const splitIds = (ids: string | undefined): string[] => unique((ids ?? "").split(","));
export const joinIds = (ids: string[]): string | undefined =>
  ids.length === 0 ? undefined : ids.join(",");

/** A feedback key can hold a comma, so each key is escaped in the list. */
export function splitKeys(keys: string | undefined): string[] {
  return unique(
    (keys ?? "").split(",").map((part) => {
      try {
        return decodeURIComponent(part);
      } catch {
        // A malformed escape in a hand-edited URL reads as the key that was typed.
        return part;
      }
    }),
  );
}

export const joinKeys = (keys: string[]): string | undefined =>
  keys.length === 0 ? undefined : keys.map(encodeURIComponent).join(",");
