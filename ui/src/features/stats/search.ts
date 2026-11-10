import type { paths } from "../../api/schema.gen.ts";
import {
  DEFAULT_RANGE,
  type RangeChoice,
  type TimeWindow,
  isRangeChoice,
  windowOf,
} from "../../design/time-range.tsx";
import { text } from "../traces/search.ts";

export type StatsInterval = NonNullable<
  paths["/projects/{project_id}/stats"]["get"]["parameters"]["query"]["interval"]
>;

const INTERVAL_MS: Record<StatsInterval, number> = {
  "1m": 60_000,
  "5m": 300_000,
  "15m": 900_000,
  "1h": 3_600_000,
  "6h": 21_600_000,
  "1d": 86_400_000,
};

/** Every interval of the contract, shortest first. */
export const INTERVALS = Object.keys(INTERVAL_MS) as StatsInterval[];

const isInterval = (value: unknown): value is StatsInterval =>
  INTERVALS.some((interval) => interval === value);

/** The width of a bucket, in milliseconds, from a response's `interval`. */
export const intervalMs = (interval: string): number =>
  isInterval(interval) ? INTERVAL_MS[interval] : INTERVAL_MS["1h"];

/** The search params of the Stats screen. A default is left out, so links stay short. */
export type StatsSearch = {
  range?: RangeChoice;
  from?: string;
  to?: string;
  interval?: StatsInterval;
  /** Only ever `false`: counting root runs only is the default. */
  root_only?: false;
};

export function parseStatsSearch(raw: Record<string, unknown>): StatsSearch {
  const range = isRangeChoice(raw.range) && raw.range !== DEFAULT_RANGE ? raw.range : undefined;
  // Every key is set, undefined included: the router lays this over the raw params, so a
  // key left out would keep what the URL held, such as an interval that does not exist.
  return {
    range,
    from: range === "custom" ? text(raw.from) : undefined,
    to: range === "custom" ? text(raw.to) : undefined,
    interval: isInterval(raw.interval) ? raw.interval : undefined,
    root_only: raw.root_only === false || raw.root_only === "false" ? false : undefined,
  };
}

/** A preset ends at `now`, which is fixed when the query runs. */
export const statsWindow = (search: StatsSearch, now: number): TimeWindow =>
  windowOf({ range: search.range ?? DEFAULT_RANGE, from: search.from, to: search.to }, now);

const MAX_BUCKETS = 2000;
const TARGET_BUCKETS = 120;

/** What the range spans, whenever it runs: a preset's width does not depend on `now`. */
function spanOf(search: StatsSearch): number {
  const { from, to } = statsWindow(search, 0);
  return Date.parse(to) - Date.parse(from);
}

/**
 * The buckets the server would make, at most. It counts each aligned bucket the range
 * touches, so a range that does not start on a boundary has one more than it spans.
 */
const bucketsAtMost = (span: number, interval: StatsInterval) =>
  Math.ceil(span / INTERVAL_MS[interval]) + 1;

/** The intervals the server accepts for this range. Above 2,000 buckets it refuses. */
export function allowedIntervals(search: StatsSearch): StatsInterval[] {
  const span = spanOf(search);
  // An unusable range is the server's to refuse, and to say why.
  return span > 0
    ? INTERVALS.filter((interval) => bucketsAtMost(span, interval) <= MAX_BUCKETS)
    : INTERVALS;
}

/** The interval closest to 120 buckets, by ratio. A tie goes to the shorter one. */
function defaultInterval(span: number, allowed: StatsInterval[]): StatsInterval | null {
  if (!(span > 0)) {
    return "1h";
  }
  let best: StatsInterval | null = null;
  let bestDistance = Number.POSITIVE_INFINITY;
  for (const interval of allowed) {
    const distance = Math.abs(Math.log(span / INTERVAL_MS[interval] / TARGET_BUCKETS));
    if (distance < bestDistance) {
      best = interval;
      bestDistance = distance;
    }
  }
  return best;
}

/** The interval this range reads at. Null when none fits: the range is too long to chart. */
export function chooseInterval(search: StatsSearch): StatsInterval | null {
  const allowed = allowedIntervals(search);
  if (search.interval !== undefined && allowed.includes(search.interval)) {
    return search.interval;
  }
  return defaultInterval(spanOf(search), allowed);
}

/** The interval to keep in the URL: none when it is what the range would default to. */
export function intervalToKeep(
  search: StatsSearch,
  picked: StatsInterval,
): StatsInterval | undefined {
  const defaultForRange = chooseInterval({ ...search, interval: undefined });
  return picked === defaultForRange ? undefined : picked;
}
