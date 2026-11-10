/** The search params of the dataset screens. docs/ui.md section 7.9. */

export type DatasetsSearch = {
  /** Part of a name. */
  q?: string;
};

/** Which version a read names: at most one of the three. */
export type VersionPin = {
  version?: number;
  tag?: string;
  as_of?: string;
};

export type DatasetSearch = VersionPin & {
  split?: string[];
};

function text(value: unknown): string | undefined {
  if (typeof value === "number") {
    return String(value);
  }
  return typeof value === "string" && value.trim() !== "" ? value : undefined;
}

export function parseDatasetsSearch(raw: Record<string, unknown>): DatasetsSearch {
  const q = text(raw.q);
  return q === undefined ? {} : { q };
}

/** A hand-edited URL can hold anything, and the API takes only one of the three. */
export function parsePin(raw: Record<string, unknown>): VersionPin {
  const version = typeof raw.version === "string" ? Number(raw.version) : raw.version;
  if (typeof version === "number" && Number.isInteger(version) && version >= 1) {
    return { version };
  }
  const tag = text(raw.tag);
  if (tag !== undefined) {
    return { tag };
  }
  const asOf = typeof raw.as_of === "string" ? raw.as_of : undefined;
  return asOf !== undefined && !Number.isNaN(Date.parse(asOf)) ? { as_of: asOf } : {};
}

function splits(value: unknown): string[] | undefined {
  const named = Array.isArray(value) ? value : [value];
  const names = [
    ...new Set(
      named.flatMap((item): string[] => {
        const name = text(item);
        return name === undefined ? [] : [name];
      }),
    ),
  ];
  return names.length > 0 ? names : undefined;
}

export function parseDatasetSearch(raw: Record<string, unknown>): DatasetSearch {
  const split = splits(raw.split);
  return { ...parsePin(raw), ...(split === undefined ? {} : { split }) };
}

/** Whether the read names a version instead of following the latest. */
export const isPinned = (pin: VersionPin): boolean =>
  pin.version !== undefined || pin.tag !== undefined || pin.as_of !== undefined;

/** The pin alone, for a link or the query of a read. */
export function pinOf(search: VersionPin): VersionPin {
  if (search.version !== undefined) {
    return { version: search.version };
  }
  if (search.tag !== undefined) {
    return { tag: search.tag };
  }
  return search.as_of !== undefined ? { as_of: search.as_of } : {};
}
