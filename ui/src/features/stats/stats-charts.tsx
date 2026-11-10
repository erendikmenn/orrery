import { type KeyboardEvent, type PointerEvent, memo, useMemo, useRef, useState } from "react";

import {
  MISSING,
  formatCost,
  formatDuration,
  formatRate,
  formatTokens,
} from "../../design/format.ts";
import {
  type AxisTick,
  axisTicks,
  barPath,
  formatBucketStart,
  linePaths,
  scaleTop,
} from "./stats-model.ts";
import type { StatsBucket } from "./use-stats.ts";

type Mark = "bar" | "ink" | "accent";

const STROKE: Record<Mark, string> = {
  bar: "stroke-bar",
  ink: "stroke-ink",
  accent: "stroke-accent",
};
const FILL: Record<Mark, string> = { bar: "fill-bar", ink: "fill-ink", accent: "fill-accent" };
const SWATCH: Record<Mark, string> = { bar: "bg-bar", ink: "bg-ink", accent: "bg-accent" };

type Value = number | null | undefined;

type Series = { label: string; mark: Mark; value: (bucket: StatsBucket) => Value };

type ChartSpec = {
  title: string;
  kind: "bars" | "lines";
  series: Series[];
  format: (value: Value) => string;
};

const formatCount = (value: Value) => (value == null ? MISSING : value.toLocaleString("en-US"));

/** Accent appears only when something failed: a flat error rate of 0 is not "look here". */
function chartsOf(buckets: StatsBucket[]): ChartSpec[] {
  const anyFailure = buckets.some((bucket) => bucket.error_count > 0);
  return [
    {
      title: "Runs and errors",
      kind: "bars",
      series: [
        { label: "runs", mark: "bar", value: (bucket) => bucket.run_count },
        ...(anyFailure
          ? ([
              { label: "errors", mark: "accent", value: (bucket) => bucket.error_count },
            ] satisfies Series[])
          : []),
      ],
      format: formatCount,
    },
    {
      title: "Error rate",
      kind: "lines",
      series: [
        {
          label: "error rate",
          mark: anyFailure ? "accent" : "bar",
          value: (bucket) => bucket.error_rate,
        },
      ],
      format: formatRate,
    },
    {
      title: "Latency",
      kind: "lines",
      series: [
        { label: "p50", mark: "bar", value: (bucket) => bucket.latency_p50_ms },
        { label: "p99", mark: "ink", value: (bucket) => bucket.latency_p99_ms },
      ],
      format: formatDuration,
    },
    {
      title: "First token p50",
      kind: "lines",
      series: [{ label: "p50", mark: "ink", value: (bucket) => bucket.first_token_p50_ms }],
      format: formatDuration,
    },
    {
      title: "Tokens",
      kind: "bars",
      series: [{ label: "tokens", mark: "bar", value: (bucket) => bucket.total_tokens }],
      format: formatTokens,
    },
    {
      title: "Cost",
      kind: "lines",
      series: [{ label: "cost", mark: "ink", value: (bucket) => bucket.total_cost }],
      format: formatCost,
    },
  ];
}

function Marks({ spec, buckets, top }: { spec: ChartSpec; buckets: StatsBucket[]; top: number }) {
  return (
    <svg
      aria-hidden="true"
      viewBox={`0 0 ${buckets.length} 100`}
      preserveAspectRatio="none"
      className="block h-24 w-full overflow-visible border-b border-line"
    >
      {spec.series.map((series) => {
        const values = buckets.map(series.value);
        if (spec.kind === "bars") {
          return <path key={series.label} d={barPath(values, top)} className={FILL[series.mark]} />;
        }
        const { line, dots } = linePaths(values, top);
        const stroke = `fill-none ${STROKE[series.mark]}`;
        return (
          <g key={series.label}>
            {line === "" ? null : (
              <path
                d={line}
                className={stroke}
                vectorEffect="non-scaling-stroke"
                strokeWidth={1.5}
                strokeLinejoin="round"
                strokeLinecap="round"
              />
            )}
            {dots === "" ? null : (
              <path
                d={dots}
                className={stroke}
                vectorEffect="non-scaling-stroke"
                strokeWidth={4}
                strokeLinecap="round"
              />
            )}
          </g>
        );
      })}
    </svg>
  );
}

function Chart({ spec, buckets }: { spec: ChartSpec; buckets: StatsBucket[] }) {
  const top = useMemo(
    () => scaleTop(spec.series.flatMap((series) => buckets.map(series.value))),
    [spec, buckets],
  );
  const hasValue = buckets.some((bucket) =>
    spec.series.some((series) => series.value(bucket) != null),
  );
  return (
    <figure className="flex flex-col gap-1">
      <figcaption className="flex flex-wrap items-center gap-x-3 px-1 text-label text-muted">
        <span className="font-medium">{spec.title}</span>
        {spec.series.length > 1 ? (
          <span className="flex gap-3">
            {spec.series.map((series) => (
              <span key={series.label} className="inline-flex items-center gap-1">
                <span aria-hidden="true" className={`size-2 rounded-xs ${SWATCH[series.mark]}`} />
                {series.label}
              </span>
            ))}
          </span>
        ) : null}
        <span className="ml-auto font-mono">
          max {hasValue ? spec.format(top === 1 && maxIsZero(spec, buckets) ? 0 : top) : MISSING}
        </span>
      </figcaption>
      <Marks spec={spec} buckets={buckets} top={top} />
    </figure>
  );
}

/** A scale of 1 stands in for a range of zeros, which must read as 0, not 1. */
function maxIsZero(spec: ChartSpec, buckets: StatsBucket[]): boolean {
  return buckets.every((bucket) => spec.series.every((series) => (series.value(bucket) ?? 0) <= 0));
}

const Charts = memo(function Charts({ buckets }: { buckets: StatsBucket[] }) {
  const specs = useMemo(() => chartsOf(buckets), [buckets]);
  return (
    <div className="flex flex-col gap-4">
      {specs.map((spec) => (
        <Chart key={spec.title} spec={spec} buckets={buckets} />
      ))}
    </div>
  );
});

function TimeAxis({ ticks }: { ticks: AxisTick[] }) {
  return (
    <div aria-hidden="true" className="relative mt-1 h-4 font-mono text-axis text-muted">
      {ticks.map((tick) => (
        <span
          key={tick.percent}
          style={tick.edge === "end" ? { right: 0 } : { left: `${tick.percent}%` }}
          className={`absolute top-0 whitespace-nowrap ${tick.edge === null ? "-translate-x-1/2" : ""} ${tick.minor ? "hidden wide:inline" : ""}`}
        >
          {tick.label}
        </span>
      ))}
    </div>
  );
}

/** The figures of a bucket, each named, in the order of the totals. */
function bucketFacts(bucket: StatsBucket): [string, string][] {
  return [
    ["runs", formatCount(bucket.run_count)],
    ["errors", formatCount(bucket.error_count)],
    ["error rate", formatRate(bucket.error_rate)],
    ["rootless traces", formatCount(bucket.rootless_trace_count)],
    ["rootless with errors", formatCount(bucket.rootless_error_trace_count)],
    ["p50", formatDuration(bucket.latency_p50_ms)],
    ["p99", formatDuration(bucket.latency_p99_ms)],
    ["first token", formatDuration(bucket.first_token_p50_ms)],
    ["tokens", formatTokens(bucket.total_tokens)],
    ["cost", formatCost(bucket.total_cost)],
  ];
}

const PAGE_STEP = 10;

export function StatsCharts({ buckets, interval }: { buckets: StatsBucket[]; interval: string }) {
  const [cursor, setCursor] = useState<number | null>(null);
  const count = buckets.length;
  const at = cursor !== null && cursor < count ? cursor : null;
  const bucket = at === null ? undefined : buckets[at];
  const ticks = useMemo(() => axisTicks(buckets, interval), [buckets, interval]);
  // A press also moves the native slider, whose rounding can land on the next bucket. What
  // the pointer is over wins; a screen reader's change, with no press, still counts.
  const pressed = useRef(false);

  const fromPointer = (event: PointerEvent<HTMLInputElement>) => {
    const box = event.currentTarget.getBoundingClientRect();
    if (box.width > 0 && count > 0) {
      const fraction = (event.clientX - box.left) / box.width;
      setCursor(Math.min(count - 1, Math.max(0, Math.floor(fraction * count))));
    }
  };

  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    const last = count - 1;
    const here = at ?? last;
    const moves: Record<string, number> = {
      ArrowRight: Math.min(last, here + 1),
      ArrowUp: Math.min(last, here + 1),
      ArrowLeft: Math.max(0, here - 1),
      ArrowDown: Math.max(0, here - 1),
      PageUp: Math.min(last, here + PAGE_STEP),
      PageDown: Math.max(0, here - PAGE_STEP),
      Home: 0,
      End: last,
    };
    const next = moves[event.key];
    if (next !== undefined) {
      event.preventDefault();
      setCursor(next);
    }
  };

  const facts = bucket ? bucketFacts(bucket) : null;
  const spoken =
    bucket && facts
      ? `${formatBucketStart(bucket.start)}: ${facts.map(([name, value]) => `${name} ${value}`).join(", ")}`
      : "No interval selected";

  return (
    <div className="flex shrink-0 flex-col px-5 pt-3 pb-2">
      <div className="sticky top-0 z-10 min-h-24 bg-bg pb-2 font-mono text-label wide:min-h-11">
        {bucket && facts ? (
          <dl className="flex flex-wrap gap-x-3">
            <div className="flex gap-1.5">
              <dt className="sr-only">Interval from</dt>
              <dd className="font-medium">
                <time dateTime={bucket.start} title={bucket.start}>
                  {formatBucketStart(bucket.start)}
                </time>
              </dd>
            </div>
            {facts.map(([name, value]) => (
              <div key={name} className="flex gap-1.5">
                <dt className="text-muted">{name}</dt>
                <dd>{value}</dd>
              </div>
            ))}
          </dl>
        ) : (
          <p className="font-sans text-body text-muted">
            Point at a chart, or focus it and use the arrow keys, to read one interval.
          </p>
        )}
      </div>
      <div className="relative">
        <Charts buckets={buckets} />
        {at !== null ? (
          <div
            aria-hidden="true"
            className="pointer-events-none absolute inset-y-0 w-px bg-muted"
            style={{ left: `${((at + 0.5) / count) * 100}%` }}
          />
        ) : null}
        <input
          type="range"
          aria-label="Read one interval"
          min={0}
          max={Math.max(0, count - 1)}
          value={at ?? Math.max(0, count - 1)}
          aria-valuetext={spoken}
          onChange={(event) => {
            if (!pressed.current) {
              setCursor(Number(event.target.value));
            }
          }}
          onKeyDown={onKeyDown}
          onPointerMove={fromPointer}
          onPointerDown={(event) => {
            pressed.current = true;
            // Held by the pointer, so its release always arrives here and ends the press.
            event.currentTarget.setPointerCapture(event.pointerId);
            fromPointer(event);
          }}
          onPointerUp={() => {
            pressed.current = false;
          }}
          onPointerCancel={() => {
            pressed.current = false;
          }}
          onPointerLeave={(event) => {
            if (event.pointerType === "mouse") {
              setCursor(null);
            }
          }}
          className="absolute inset-0 m-0 h-full w-full cursor-crosshair touch-pan-y scroll-mt-24 appearance-none rounded-md bg-transparent wide:scroll-mt-11 [&::-moz-range-thumb]:size-0 [&::-moz-range-thumb]:border-0 [&::-webkit-slider-thumb]:size-0 [&::-webkit-slider-thumb]:appearance-none"
        />
      </div>
      <TimeAxis ticks={ticks} />
    </div>
  );
}
