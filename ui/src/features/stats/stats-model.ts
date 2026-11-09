import type { StatsBucket } from "./use-stats.ts";
import { intervalMs } from "./search.ts";

/** The drawing space of one chart: a bucket is one unit wide, and height is 0 to 100. */
const CHART_TOP = 96;
const MIN_BAR = 2;

/** The top of a chart's scale. Nothing above 0 gets a scale of 1, so zeros lie flat. */
export const scaleTop = (values: (number | null | undefined)[]): number => {
  const known = values.filter((value): value is number => value !== null && value !== undefined);
  const top = known.length > 0 ? Math.max(...known) : 0;
  return top > 0 ? top : 1;
};

const round = (n: number) => Math.round(n * 100) / 100;

/** One path of bars. Zero and null draw nothing; a positive value always shows. */
export function barPath(values: (number | null | undefined)[], top: number): string {
  let path = "";
  values.forEach((value, index) => {
    if (value === null || value === undefined || value <= 0) {
      return;
    }
    const height = Math.max(MIN_BAR, (value / top) * CHART_TOP);
    path += `M${round(index + 0.1)} 100V${round(100 - height)}H${round(index + 0.9)}V100Z`;
  });
  return path;
}

const yOf = (value: number, top: number) => round(100 - (value / top) * CHART_TOP);

export type LinePaths = {
  /** The joined points, broken at every gap. */
  line: string;
  /** A point with a gap on both sides, which a line could not show. */
  dots: string;
};

/** A line through the known values. A null is a gap, never 0: docs/ui.md section 7.6. */
export function linePaths(values: (number | null | undefined)[], top: number): LinePaths {
  let line = "";
  let dots = "";
  let joining = false;
  values.forEach((value, index) => {
    if (value === null || value === undefined) {
      joining = false;
      return;
    }
    const x = index + 0.5;
    const y = yOf(value, top);
    const previous = values[index - 1];
    const next = values[index + 1];
    const isolated =
      (previous === null || previous === undefined) && (next === null || next === undefined);
    if (isolated) {
      dots += `M${x} ${y}h0`;
    } else {
      line += `${joining ? "L" : "M"}${x} ${y}`;
    }
    joining = true;
  });
  return { line, dots };
}

const TIME = new Intl.DateTimeFormat("en-GB", {
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});
const DAY = new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric" });
const DAY_AND_TIME = new Intl.DateTimeFormat("en-US", {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});

/** `Nov 7, 11:00`, in the browser's time zone, as the range control is. */
export const formatBucketStart = (start: string): string => {
  const at = new Date(start);
  return Number.isNaN(at.getTime()) ? start : DAY_AND_TIME.format(at);
};

const FORTY_EIGHT_HOURS = 172_800_000;

/** Where to mark the shared time axis: edges and quarters of the range. */
export type AxisTick = { percent: number; label: string; edge: "start" | "end" | null };

export function axisTicks(buckets: StatsBucket[], interval: string): AxisTick[] {
  const count = buckets.length;
  const first = buckets[0];
  const last = buckets[count - 1];
  if (first === undefined || last === undefined) {
    return [];
  }
  const start = Date.parse(first.start);
  const end = Date.parse(last.start) + intervalMs(interval);
  const span = end - start;
  const format = (at: number) => (span < FORTY_EIGHT_HOURS ? TIME.format(at) : DAY.format(at));
  return [0, 0.25, 0.5, 0.75, 1].map((fraction, tick) => {
    const index = Math.round(fraction * count);
    const at = index >= count ? end : Date.parse(buckets[index]?.start ?? last.start);
    return {
      percent: (index / count) * 100,
      label: Number.isNaN(at) ? "" : format(at),
      edge: tick === 0 ? "start" : tick === 4 ? "end" : null,
    };
  });
}
