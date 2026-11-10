import {
  DEFAULT_RANGE,
  type RangeChoice,
  type TimeWindow,
  isRangeChoice,
  windowOf,
} from "../../design/time-range.tsx";
import { text } from "../traces/search.ts";

/** The search params of the Threads list: time and search are all a query takes (L6). */
export type ThreadsSearch = {
  q?: string;
  range?: RangeChoice;
  from?: string;
  to?: string;
};

export function parseThreadsSearch(raw: Record<string, unknown>): ThreadsSearch {
  const range = isRangeChoice(raw.range) && raw.range !== DEFAULT_RANGE ? raw.range : undefined;
  // Every key is set, undefined included: the router lays this over the raw params, so a
  // key left out would keep what the URL held, such as a range that does not exist.
  return {
    q: text(raw.q),
    range,
    from: range === "custom" ? text(raw.from) : undefined,
    to: range === "custom" ? text(raw.to) : undefined,
  };
}

/** A preset ends at `now`, which is fixed when the query runs: pages of one query agree. */
export const threadsWindow = (search: ThreadsSearch, now: number): TimeWindow =>
  windowOf({ range: search.range ?? DEFAULT_RANGE, from: search.from, to: search.to }, now);
